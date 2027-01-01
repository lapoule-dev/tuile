// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Steering: everything that moves or changes the view without being a
//! gesture, as one vocabulary.
//!
//! [`Command`] is that vocabulary. A key press, a steering URL from another
//! program and (for the start view) the command line all end in the same
//! values, checked by the same table of bounds in [`crate::start`], and applied
//! by the same code — so a place reached by a script is exactly the place
//! reached by a flag.
//!
//! # Steering from outside
//!
//! A running viewer takes commands as URLs of the scheme [`scheme`]. On macOS
//! the application bundle registers the scheme, so the system delivers them:
//!
//! ```text
//! open "tuile://goto?lon=-2.86&lat=52.51&altitude=1200&heading=0&pitch=30"
//! osascript -e 'tell application "Tuile" to open location "tuile://north"'
//! ```
//!
//! | URL | effect |
//! |---|---|
//! | `tuile://goto?lon=&lat=&altitude=&heading=&pitch=` | puts the eye there; what is left out keeps its present value |
//! | `tuile://goto?…&time=&timeOffset=&timeRate=` | also sets the scene's clock, as `--time`, `--time-offset` and `--time-rate` do: see below |
//! | `tuile://north` | north up, about the point at the centre of the view |
//! | `tuile://here` | centres on the current location (the system still asks the person) |
//! | `tuile://view?freeze=on\|off&wireframe=on\|off&labels=on\|off&lighting=on\|off&sea=on\|off&survey-terrain=automatic\|off&diagnostic=normal\|unlit\|coverage\|geometry\|levels\|lag\|cap` | the display switches, and the diagnostic view `D` cycles; `labels` writes each tile's terrain and imagery levels on it (`T12 · I11→13`) and outlines the tiles, over the real picture and its imagery; the level views `levels`, `lag` and `cap` write them too, over their colours; `lighting` lights the ground by the sun and draws the air over it, or draws the imagery as sampled — off by default, kept for the next session (`crate::lighting`); `sea` draws the procedural sea where the terrain says water — off by default, kept for the next session, and `on,swell=3,wind=240` states it (`crate::sea`); `survey-terrain` is `automatic` or `off`: `automatic` lays the first national LiDAR terrain model a catalogue names that can be drawn, over the relief where it reaches, `off` — the default — asks nothing of any of them, and nothing of them is resolved or selected either; taken at once, the globe composed again around it while the one on screen keeps drawing, and kept for the next session; the Relief menu is where one is chosen by name, **one at a time** (`crate::survey_terrain`) |
//! | `tuile://tileset?asset=<n>&show=on\|off` | one of the host's 3D Tiles tilesets drawn over the globe, or not |
//! | `tuile://imagery?name=<key>` | drapes another of the host's imagery layers; `name=next` takes the one after the present |
//! | `tuile://lens?focal=<millimetres>` | the camera's lens, from now on and for the next session: the focal length in millimetres on the 35 mm still frame, any value from 2 to 2000 and not only the ones the Lens menu names. A focal length **is** the field of view, in other units, so this is the one place it is said (`docs/24-camera-lens.md` L-1); the menu's stops, `G`/`H` and `Alt` with the wheel change the same thing (`crate::lens`) |
//! | `tuile://compression?mode=off\|auto\|bc7\|astc` | how the imagery is held on the GPU, from now on and for the next session: `off` RGBA8, `auto` the best block format the device holds; every drape is prepared again in the new form, the old one drawn until its replacement is up |
//! | `tuile://import?src=https://…` | fetches a configuration file and imports it, as opening it would (`crate::import`) |
//! | `tuile://telemetry?metrics=on\|off&profiling=on\|off` | the performance numbers sent to the configured collector, or not: see `tuile_telemetry` (nothing happens where none is configured) |
//! | `tuile://budget?spec=auto\|interactive\|fpv\|known_path\|film\|fpv_film&margin=&horizon_ms=&speculation_slots=&in_flight_terrain_mesh=&in_flight_tiles3d_mesh=&in_flight_drape=&in_flight_overlay=&in_flight_sea=&line=on\|off&window=on\|off\|instant\|cumulative\|reset\|graph\|table&window_levels=all\|issues&horizons=250,500,1000,2000&laplace_s=&interrupt_s=&rate_decay_s=\|inf&coast_s=&q_ground=&q_log_height=&q_angle=&reach_heights_per_s=&reach_zoom_out_per_s=&moving_heights_per_s=&prediction=context` | **a diagnostic**: forces the budget's specification (the context chooses it otherwise: ordinary navigation runs `interactive`), a few of its numbers (`in_flight_<class>=` the network loads in flight of a class, at least 1; a class left out keeps the profile's), the budget's line over the view, and the budget window — a window of its own on a desktop and on a page (a browser window the page opens), over the view on a phone (per level and per layer, drawn as gauges and bars coloured by what deserves a look — `graph`, the default — or as tables, `table`; this step or summed since its start, `reset` summing from now); `spec=auto` gives the choice back to the context (`docs/explorations/budget-eviction-prefetch-spec.md` §3.3); the prediction's numbers (`tuile_camera::predict`: horizons in ms, decays and the fling's coast in seconds, `coast_s=0` no momentum) replace the use context's from the next frame, `prediction=context` gives them back |
//!
//! ## The scene's clock in a link
//!
//! A `goto` may also say when, with the flags' grammar, read by the same
//! parser ([`tuile_atmosphere::ClockSettings::parse`]) as the flags and a
//! page's options:
//!
//! | parameter | value |
//! |---|---|
//! | `time` | `now`, `sunset`, `sunrise`, or an RFC 3339 instant (`2026-06-21T19:42:00Z`) |
//! | `timeOffset` | added to it, a signed duration: `-30m`, `-3h30m`, `45m`, `90s` |
//! | `timeRate` | scene seconds a second: `1` real time, `30`, `0` frozen, `-1` backwards |
//!
//! `sunset` and `sunrise` are the next ones *at the place the link points
//! to* — its `lon` and `lat`, the eye's present ones where it leaves them
//! out — not where the eye was before. So a link watches a sunset in the
//! Pyrenees, half an hour before it, an hour of the scene every two minutes:
//!
//! ```text
//! tuile://goto?lon=0.1418&lat=42.9365&altitude=3100&heading=290&pitch=0&time=sunset&timeOffset=-30m&timeRate=30
//! ```
//!
//! Without `time` the clock is left alone, as a left-out `lon` leaves the
//! eye; `timeRate` alone changes the rate and keeps the instant, and
//! `timeOffset` alone is refused — it has nothing to be counted from. A
//! `goto` that says only when (`goto?time=sunset`) sets the clock where the
//! eye is and does not move it. The link `C` copies carries the clock: from
//! the nearest sunset or sunrise when the clock was started from one, so
//! the link brings back the same moment of the evening whatever day it is
//! opened, and as the instant otherwise; `timeRate` when it is not 1.
//!
//! **What a URL can do is all in that table.** It moves the camera, sets the
//! scene's clock, flips two display switches and picks among the layers the
//! host listed — or, `import`, fetches a configuration file from an `https`
//! address and imports it with the same checks as a file opened by hand. It
//! reads no local file, runs nothing, and carries no credential (an `import`
//! whose address names a token is refused); anything else — an unknown command, an unknown parameter, a
//! value out of the flags' bounds, a URL longer than [`LONGEST_URL`] — is
//! dropped whole with one line in the log, and the view does not move.
//!
//! The moves themselves are written against the controller's public gestures
//! and constructors. Nothing here reaches into the camera crate, so nothing
//! here can disagree with what a drag or a wheel does to the same state.

use std::f64::consts::{PI, TAU};

use tuile_atmosphere::{ClockSettings, SceneClock};
use tuile_camera::{CameraController, GlobeCamera};
use tuile_core::geo::{ecef_to_geodetic, Geodetic};

use crate::start::StartView;

/// The URL scheme a running viewer is steered by: the host's
/// ([`crate::embed::Identity::scheme`]), `tuile` for the project's own
/// application. The bundle's `Info.plist` must declare the same word, or the
/// system delivers the URLs elsewhere.
pub(crate) fn scheme() -> &'static str {
    &crate::embed::identity().scheme
}

/// No steering URL is anywhere near this long; one that is, is not one.
pub(crate) const LONGEST_URL: usize = 512;

/// Where to put the eye. What is `None` keeps its present value, so
/// `goto?heading=90` turns the view east where it stands and
/// `goto?lon=…&lat=…` travels without changing how the eye looks.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Goto {
    pub lon: Option<f64>,
    pub lat: Option<f64>,
    pub altitude: Option<f64>,
    pub heading: Option<f64>,
    pub pitch: Option<f64>,
    /// Glide there over this many seconds rather than jump: see
    /// `app::flight`. `seconds=` in a URL, `flyTo` on a page.
    pub seconds: Option<f64>,
    /// What it says of the scene's clock: `None` leaves it alone.
    pub time: Option<Retime>,
}

/// What a link says of the scene's clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Retime {
    /// `time=`, with `timeOffset=` and `timeRate=` if given: the clock
    /// started again, a sunset or a sunrise at the place the link points to.
    Start(ClockSettings),
    /// `timeRate=` alone: the instant kept, the rate changed.
    Rate(f64),
}

/// The longest glide a URL may ask for, seconds.
pub(crate) const LONGEST_GLIDE: f64 = 60.0;

/// A diagnostic override of the budget's specification
/// (`docs/explorations/budget-eviction-prefetch-spec.md` §3.3): the
/// specification follows the use context, and this forces one — a named
/// one with a few numbers overridden — to compare them live. `kind: None`
/// clears the override: back to the context's.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct BudgetAsk {
    pub kind: Option<tuile_core::budget::SpecKind>,
    pub margin: Option<u32>,
    pub horizon_ms: Option<u32>,
    pub speculation_slots: Option<u16>,
    /// The network loads in flight per class (`in_flight_<class>=`,
    /// `tuile_core::budget::spec::in_flight_key`): a class left out runs
    /// on the profile's quota.
    pub in_flight: tuile_core::budget::PerClass<Option<u32>>,
}

impl BudgetAsk {
    /// The query the budget is given, and whether it is an override: the
    /// context's specification when nothing is forced.
    pub(crate) fn query(&self, context: tuile_core::budget::SpecKind) -> (String, bool) {
        use tuile_core::budget::Specification;
        let mut s = Specification::of_kind(self.kind.unwrap_or(context));
        if let Some(m) = self.margin {
            s.params.margin_permille = m;
        }
        if let Some(h) = self.horizon_ms {
            s.params.horizon = tuile_core::budget::Micros::from_millis(u64::from(h));
        }
        if let Some(q) = self.speculation_slots {
            s.params.speculation.slots_permille = q;
        }
        for (class, n) in self.in_flight.iter() {
            if n.is_some() {
                s.params.max_in_flight[class] = n;
            }
        }
        (s.to_query(), self.kind.is_some())
    }
}

/// The prediction's numbers asked on the `tuile://budget?…` route
/// (`tuile_camera::predict::QUERY_KEYS`): each set one replaces the use
/// context's (`PredictConfig::for_context`), and stays until asked again or
/// cleared (`prediction=context`). Small and fixed-size, so a command stays
/// a copy: horizons in milliseconds, the other numbers as `f32` (seven
/// significant digits, given back as typed: the shortest text that reads
/// back as the same `f32`; `inf` infinite).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct PredictAsk {
    /// The horizons, milliseconds, and how many (`Some` with 0: none).
    pub horizons: Option<([u16; 16], u8)>,
    /// Which of the other keys are set, a bit each in `QUERY_KEYS[1..]`'s
    /// order, and their values.
    pub set: u32,
    pub values: [f32; tuile_camera::predict::QUERY_KEYS.len() - 1],
}

impl PredictAsk {
    /// Sets `key` from `text`, checked against the prediction's grammar.
    pub(crate) fn set(&mut self, key: &str, text: &str) -> Result<(), String> {
        use tuile_camera::predict::{PredictConfig, QUERY_KEYS};
        let checked = PredictConfig::default().with_query(&format!("{key}={text}"))?;
        if key == "horizons" {
            let mut h = [0u16; 16];
            for (slot, s) in h.iter_mut().zip(&checked.horizons_s) {
                *slot = (s * 1000.0).round() as u16;
            }
            self.horizons = Some((h, checked.horizons_s.len() as u8));
            return Ok(());
        }
        let i = QUERY_KEYS
            .iter()
            .skip(1)
            .position(|k| *k == key)
            .ok_or_else(|| format!("not a prediction key: {key:?}"))?;
        self.values[i] = text.parse().map_err(|_| format!("{key} is a number"))?;
        self.set |= 1 << i;
        Ok(())
    }

    /// Whether it asks anything.
    pub(crate) fn is_empty(&self) -> bool {
        *self == PredictAsk::default()
    }

    /// `self`'s keys over `earlier`'s.
    pub(crate) fn over(&self, earlier: &PredictAsk) -> PredictAsk {
        let mut out = *earlier;
        if self.horizons.is_some() {
            out.horizons = self.horizons;
        }
        for i in 0..out.values.len() {
            if self.set & (1 << i) != 0 {
                out.values[i] = self.values[i];
                out.set |= 1 << i;
            }
        }
        out
    }

    /// The query of the keys asked (`tuile_camera::predict` grammar).
    pub(crate) fn query(&self) -> String {
        use tuile_camera::predict::QUERY_KEYS;
        let mut pairs = Vec::new();
        if let Some((h, n)) = self.horizons {
            let list: Vec<String> = h[..usize::from(n)].iter().map(u16::to_string).collect();
            pairs.push(format!("horizons={}", list.join(",")));
        }
        for (i, k) in QUERY_KEYS.iter().skip(1).enumerate() {
            if self.set & (1 << i) == 0 {
                continue;
            }
            // `f32`'s Display: the shortest text that reads back as it,
            // `inf` for the infinite.
            pairs.push(format!("{k}={}", self.values[i]));
        }
        pairs.join("&")
    }
}

/// What the budget window is asked: shown or not, which of its views, and
/// whether its cumulative view starts again from now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowAsk {
    /// Shown, or not.
    Show(bool),
    /// Shown, on this step's numbers (`false`) or the numbers summed since
    /// its start (`true`).
    Cumulative(bool),
    /// Shown, cumulative, summed from now.
    Reset,
    /// Shown, as tables (`true`) or as the board (`false`).
    Tables(bool),
    /// Shown, listing only the levels with an issue (`true`) or every
    /// level (`false`).
    Levels(bool),
    /// Shown as the preload reservoir (`true`) or as the board (`false`).
    Reservoir(bool),
    /// The reservoir's level: this one, or the auto one (`None`).
    ReservoirLevel(Option<u32>),
}

/// What is asked of the survey terrain, the national LiDAR models a
/// catalogue names (`crate::survey_terrain`).
///
/// One survey at a time is how the menu asks — a switch each, as the 3D
/// Tiles section has — and the whole of it is how a link, a flag or a
/// phone's switch asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SurveyAsk {
    /// None at all: nothing of a survey is resolved, selected or asked for.
    Off,
    /// Every survey the catalogue lists that can be drawn.
    Automatic,
    /// This one, of those the session lists, laid or not; the rest as they
    /// are.
    One { asset: i64, on: bool },
}

/// One thing the view can be told to do, whoever is telling it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Command {
    /// A diagnostic override of the budget's specification, or its end.
    Budget(BudgetAsk),
    /// The prediction's numbers, over the use context's; `None`: back to
    /// the context's alone.
    Predict(Option<PredictAsk>),
    /// The budget's line over the view (its specification, the tiles under
    /// their need), shown or not.
    BudgetLine(bool),
    /// The budget window over the view (`crate::app`'s `budget_window`).
    BudgetWindow(WindowAsk),
    Goto(Goto),
    NorthUp,
    /// Centre on the current location.
    Here,
    Freeze(bool),
    Wireframe(bool),
    /// Each tile's terrain and imagery levels written on it, without a
    /// level view (`app::tile_labels`); the level views show them anyway.
    TileLabels(bool),
    /// Drape the host's imagery layer of this index — see
    /// [`crate::embed::ViewerHost::imagery`]. An index and not a name, so the
    /// command is checked once, where it is read, against the list.
    Imagery(usize),
    /// The layer after the present one, round the list.
    NextImagery,
    /// Draw this diagnostic view — an index into the views `D` cycles, 0
    /// being the real picture.
    Diagnostic(usize),
    /// Light the ground, or draw it as sampled: the viewer's setting
    /// (`crate::lighting`), kept for the next session.
    Lighting(crate::lighting::Lighting),
    /// Draw the procedural sea, or the imagery's water: the viewer's setting
    /// (`crate::sea`), kept for the next session.
    Sea(crate::sea::Sea),
    /// The camera's lens: the viewer's setting (`crate::lens`), kept for the
    /// next session. Its focal length is the camera's field of view in other
    /// units (`docs/24-camera-lens.md` L-1), so applying it sets `fovy` and
    /// nothing else has to be propagated.
    Lens(crate::lens::Lens),
    /// The survey terrains a catalogue names — the national LiDAR models —
    /// laid over the globe's relief, or not asked for at all: the viewer's
    /// Relief menu (`crate::survey_terrain`), kept for the next session and
    /// taken on this one, which is composed again around the answer.
    Surveys(SurveyAsk),
    /// How far a tile's ground mesh may depart from the grid its source
    /// samples: the viewer's Relief menu (`crate::ground_mesh`), kept for
    /// the next session, which is the one built to it.
    GroundMesh(tuile_terrain::Simplification),
    /// How finely the ground is chosen, against the profile's own rule: 2 is
    /// each tile as from half as far. Only a page asks it
    /// (`WebViewer::detail`).
    #[cfg(target_arch = "wasm32")]
    Detail(f64),
    /// How far beside the view the ground is chosen too, in degrees on every
    /// side, over the traversal's own margin. Only a page asks it
    /// (`WebViewer::margin`).
    #[cfg(target_arch = "wasm32")]
    Margin(f64),
    /// Put a link to the present view on the clipboard.
    CopyLink,
    /// Go where the link on the clipboard says, if it holds one.
    PasteLink,
    /// Save the picture drawn, with the view in its EXIF: see `crate::photo`.
    Snapshot,
    /// Show the keys and the flags, in a window: from the menu bar.
    #[cfg_attr(
        not(all(target_os = "macos", feature = "application")),
        allow(dead_code)
    )]
    ShowKeys,
    /// Ask for a configuration file to import, in the system's open panel:
    /// *File › Open Configuration…*.
    #[cfg_attr(
        not(all(target_os = "macos", feature = "application")),
        allow(dead_code)
    )]
    OpenConfiguration,
    /// The scene's clock at this instant (Unix seconds UTC), running at this
    /// rate from now on.
    Clock {
        instant: f64,
        rate: f64,
    },
    /// The scene's clock back to the present, in real time.
    ClockNow,
    /// The session recorded, or the recording closed.
    Record(bool),
    /// The host's 3D Tiles tileset of this asset number drawn over the
    /// globe, or not: see `crate::surface`.
    Tileset {
        asset: i64,
        on: bool,
    },
    /// The metrics pushed to the configured collector, or not
    /// (`tuile_telemetry::set_metrics`).
    Metrics(bool),
    /// The CPU profiles taken and pushed, or not
    /// (`tuile_telemetry::set_profiling`).
    Profiling(bool),
    /// The base layer's far tiles drawn from its substitute — tiles `gap`
    /// levels or more below the finest drawn, `hysteresis` levels of
    /// hysteresis — or (`None`) from the layer itself: a fallback
    /// specification, for a host whose layer has a substitute
    /// (`docs/explorations/imagery-layer-substitution.md`).
    Fallback(Option<(u32, u32)>),
    /// How the imagery is held on the GPU from now on — RGBA8 when off, a
    /// block format otherwise — and kept for the next session: see
    /// `crate::app::compression`.
    Compression(tuile_wgpu::ImageryCompression),
    /// The scene being played ([`crate::scene::Played`]) played or paused,
    /// and moved to a second of picture.
    Scene(SceneAsk),
}

/// What `tuile://scene?playing=on|off&at=<seconds>` asks of a played scene:
/// each part left out leaves what it says as it is.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct SceneAsk {
    /// Played, or paused.
    pub(crate) playing: Option<bool>,
    /// The second of picture to show, from the first.
    pub(crate) at_s: Option<f64>,
}

/// The ask of a `scene` URL's `pairs`.
fn scene_ask(pairs: &[(&str, &str)]) -> Result<SceneAsk, String> {
    let mut ask = SceneAsk::default();
    for (key, value) in pairs {
        match *key {
            "playing" => {
                ask.playing = Some(match *value {
                    "on" => true,
                    "off" => false,
                    _ => return Err(format!("playing is on or off, not {value:?}")),
                })
            }
            "at" => {
                let seconds: f64 = value
                    .parse()
                    .map_err(|_| format!("at is a number of seconds, not {value:?}"))?;
                if !(seconds.is_finite() && seconds >= 0.0) {
                    return Err(format!("at is a second of picture, from 0, not {value:?}"));
                }
                ask.at_s = Some(seconds);
            }
            _ => return Err(format!("scene takes playing and at, not {key:?}")),
        }
    }
    if ask == SceneAsk::default() {
        return Err("scene takes playing=on|off, at=<seconds>, or both".to_owned());
    }
    Ok(ask)
}

/// Which of `layers` a person, a flag, a URL or a script means by `text`: a
/// layer's key, its name, or the catalogue entry it stands for
/// ([`crate::embed::ImageryChoice::same_as`]), in any case. One reading for
/// all four.
pub(crate) fn layer_named(
    layers: &[crate::embed::ImageryChoice],
    text: &str,
) -> Result<usize, String> {
    let wanted = text.trim();
    layers
        .iter()
        .position(|l| {
            l.key.eq_ignore_ascii_case(wanted)
                || l.name.eq_ignore_ascii_case(wanted)
                || l.same_as
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(wanted))
        })
        .ok_or_else(|| {
            let known: Vec<&str> = layers.iter().map(|l| l.key.as_str()).collect();
            format!(
                "there is no imagery layer {wanted:?}; the layers are: {}",
                known.join(", ")
            )
        })
}

/// What reaches the render loop from outside it: a URL still to be read, or a
/// command a script already spelt out.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(
    not(all(target_os = "macos", feature = "application")),
    allow(dead_code)
)]
pub(crate) enum Request {
    Url(String),
    Do(Command),
    /// A few words from the host onto the recording, on the frame being
    /// drawn: what it did (`tuile_tape::session::NOTES_TOPIC`). Nothing
    /// without a recording. A request of its own, not a [`Command`]: a
    /// command is `Copy`, and these are words.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Note(String),
    /// The most the page's next recordings in memory may hold, bytes, as
    /// the page states it (`WebViewer::record`): held to the ceiling its
    /// heap allows. Only a page records in memory.
    #[cfg(target_arch = "wasm32")]
    RecordBound(u64),
    /// A script's `set imagery to "…"`: a layer by key or name, still to be
    /// looked up in the host's list.
    Imagery(String),
    /// The clipboard's text, read for "go to copied link" by a platform
    /// whose clipboard answers later: see `crate::desktop::Pasted`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Pasted(Option<String>),
    /// A configuration file's name and text, to import (`crate::import`):
    /// shared with or opened in the application, or fetched for a link.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Import {
        file: String,
        text: String,
    },
    /// A configuration file on disk, to read and import: opened from the
    /// Finder, *File › Open…*, or handed over by the system.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    ImportFile(std::path::PathBuf),
    /// An import that failed on its way to the loop — a link's file that
    /// could not be fetched — and why.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    ImportFailed(String),
}

impl Goto {
    /// Whether it says where, rather than only how long to take or when.
    pub(crate) fn says_where(&self) -> bool {
        [self.lon, self.lat, self.altitude, self.heading, self.pitch]
            .iter()
            .any(Option::is_some)
    }

    /// A goto from numbers a script handed over, held to the flags' bounds
    /// like everything else: `(name, value)` pairs, names as in the URLs.
    #[cfg_attr(
        not(all(target_os = "macos", feature = "application")),
        allow(dead_code)
    )]
    pub(crate) fn from_numbers(pairs: &[(&str, f64)]) -> Result<Self, String> {
        let mut goto = Self::default();
        for (name, value) in pairs {
            let value = crate::start::checked(name, *value)?;
            match *name {
                "lon" => goto.lon = Some(value),
                "lat" => goto.lat = Some(value),
                "altitude" => goto.altitude = Some(value),
                "heading" => goto.heading = Some(value),
                _ => goto.pitch = Some(value),
            }
        }
        if !goto.says_where() {
            return Err("go to says nowhere: give at least one parameter".to_owned());
        }
        Ok(goto)
    }
}

/// The class whose network loads in flight `key` sets on the `budget`
/// route (`in_flight_drape`, …), if it is such a key.
fn in_flight_class(key: &str) -> Option<tuile_core::budget::Class> {
    tuile_core::budget::Class::ALL
        .into_iter()
        .find(|c| tuile_core::budget::spec::in_flight_key(*c) == key)
}

/// Reads a steering URL into the commands it carries — several, for
/// `view?freeze=on&wireframe=on` — or says why it carries none.
///
/// All or nothing: one bad parameter refuses the whole URL, because half of a
/// `goto` is a different place from the one that was meant.
pub(crate) fn parse_url(url: &str) -> Result<Vec<Command>, String> {
    parse_url_among(url, &[])
}

/// [`parse_url`], for a session whose host offers `layers`: the only URLs it
/// adds are the ones that name one of them.
pub(crate) fn parse_url_among(
    url: &str,
    layers: &[crate::embed::ImageryChoice],
) -> Result<Vec<Command>, String> {
    if url.len() > LONGEST_URL {
        return Err(format!("a steering URL of {} bytes is not one", url.len()));
    }
    let (scheme, rest) = url
        .trim()
        .split_once(':')
        .ok_or_else(|| "not a URL".to_owned())?;
    if !scheme.eq_ignore_ascii_case(self::scheme()) {
        return Err(format!(
            "the scheme is {:?}, not {scheme:?}",
            self::scheme()
        ));
    }
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (name, query) = rest.split_once('?').unwrap_or((rest, ""));
    let name = name.trim_end_matches('/').to_ascii_lowercase();
    let mut pairs = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| format!("{pair:?} is not `name=value`"))?;
        if pairs.iter().any(|(seen, _)| *seen == key) {
            return Err(format!("{key:?} given twice"));
        }
        pairs.push((key, value));
    }
    let bare = |command: Command| {
        if pairs.is_empty() {
            Ok(vec![command])
        } else {
            Err(format!("{name:?} takes no parameter"))
        }
    };
    match name.as_str() {
        "goto" => {
            let mut goto = Goto::default();
            let (mut time, mut offset, mut rate) = (None, None, None);
            for (key, text) in &pairs {
                let clock = match *key {
                    "time" => Some(&mut time),
                    "timeOffset" => Some(&mut offset),
                    "timeRate" => Some(&mut rate),
                    _ => None,
                };
                if let Some(slot) = clock {
                    *slot = Some(*text);
                    continue;
                }
                if *key == "seconds" {
                    goto.seconds = Some(
                        text.parse::<f64>()
                            .ok()
                            .filter(|s| (0.0..=LONGEST_GLIDE).contains(s))
                            .ok_or_else(|| {
                                format!("seconds is between 0 and {LONGEST_GLIDE}, not {text:?}")
                            })?,
                    );
                    continue;
                }
                let value = crate::start::value(key, text)?;
                match *key {
                    "lon" => goto.lon = Some(value),
                    "lat" => goto.lat = Some(value),
                    "altitude" => goto.altitude = Some(value),
                    "heading" => goto.heading = Some(value),
                    // `value` refused every name that is not one of the five.
                    _ => goto.pitch = Some(value),
                }
            }
            goto.time = retime(time, offset, rate)?;
            if !goto.says_where() && goto.time.is_none() {
                return Err("goto says nothing: give at least one of lon, lat, \
                            altitude, heading, pitch, time, timeRate"
                    .to_owned());
            }
            Ok(vec![Command::Goto(goto)])
        }
        "north" => bare(Command::NorthUp),
        "here" => bare(Command::Here),
        "snapshot" => bare(Command::Snapshot),
        "imagery" => match pairs.as_slice() {
            [("name", "next")] => Ok(vec![Command::NextImagery]),
            [("name", name)] => Ok(vec![Command::Imagery(layer_named(layers, name)?)]),
            _ => Err("imagery takes exactly one parameter, name=".to_owned()),
        },
        "tileset" => {
            let (mut asset, mut on) = (None, None);
            for (key, text) in &pairs {
                match *key {
                    "asset" => {
                        asset = Some(text.parse::<i64>().map_err(|_| {
                            format!("asset is a tileset's asset number, not {text:?}")
                        })?)
                    }
                    "show" => {
                        on = Some(match *text {
                            "on" => true,
                            "off" => false,
                            _ => return Err(format!("show is on or off, not {text:?}")),
                        })
                    }
                    _ => return Err(format!("tileset takes asset= and show=, not {key:?}")),
                }
            }
            match (asset, on) {
                (Some(asset), Some(on)) => Ok(vec![Command::Tileset { asset, on }]),
                _ => Err("tileset takes asset= and show=on|off".to_owned()),
            }
        }
        "lens" => {
            if pairs.is_empty() {
                return Err("a lens changes nothing: give focal=".to_owned());
            }
            let said: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
            Ok(vec![Command::Lens(crate::lens::Lens::named(
                &said.join(","),
            )?)])
        }
        "compression" => match pairs.as_slice() {
            [("mode", mode)] => Ok(vec![Command::Compression(tuile_wgpu::compression_named(
                mode,
            )?)]),
            _ => Err("compression takes exactly one parameter, mode=off|auto|bc7|astc".to_owned()),
        },
        "fallback" => match pairs.as_slice() {
            [("show", "off")] => Ok(vec![Command::Fallback(None)]),
            _ => {
                let query: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
                let spec = tuile_core::budget::FallbackSpec::from_query(&query.join("&"))
                    .map_err(|e| e.to_string())?;
                match spec.rules.as_slice() {
                    [rule] if rule.layer.0 == 0 => {
                        Ok(vec![Command::Fallback(Some((rule.gap, rule.hysteresis)))])
                    }
                    _ => Err("fallback takes gap= and hysteresis=, or show=off".to_owned()),
                }
            }
        },
        "telemetry" => {
            if pairs.is_empty() {
                return Err("telemetry changes nothing: give metrics= or profiling=".to_owned());
            }
            pairs
                .iter()
                .map(|(key, text)| {
                    let on = match *text {
                        "on" => true,
                        "off" => false,
                        _ => return Err(format!("{key} is on or off, not {text:?}")),
                    };
                    match *key {
                        "metrics" => Ok(Command::Metrics(on)),
                        "profiling" => Ok(Command::Profiling(on)),
                        _ => Err(format!(
                            "telemetry takes metrics= and profiling=, not {key:?}"
                        )),
                    }
                })
                .collect()
        }
        "budget" => {
            if pairs.is_empty() {
                return Err("budget changes nothing: give spec=, margin=, horizon_ms=, \
                     speculation_slots=, in_flight_<class>= or line="
                    .to_owned());
            }
            let mut ask = BudgetAsk::default();
            let mut forced = false;
            let mut out = Vec::new();
            let mut predict = PredictAsk::default();
            for (key, text) in &pairs {
                let number = || {
                    text.parse::<u32>()
                        .map_err(|_| format!("{key} is a whole number, not {text:?}"))
                };
                match *key {
                    "spec" if *text == "auto" => forced = true,
                    "spec" => {
                        let kind = tuile_core::budget::SpecKind::from_label(text).ok_or_else(|| {
                            format!(
                                "spec is auto or one of {}, not {text:?}",
                                tuile_core::budget::SpecKind::ALL
                                    .map(|k| k.label())
                                    .join(", ")
                            )
                        })?;
                        ask.kind = Some(kind);
                        forced = true;
                    }
                    "margin" => {
                        ask.margin = Some(number()?);
                        forced = true;
                    }
                    "horizon_ms" => {
                        ask.horizon_ms = Some(number()?);
                        forced = true;
                    }
                    "speculation_slots" => {
                        let n = number()?;
                        ask.speculation_slots =
                            Some(u16::try_from(n).map_err(|_| format!("{key} is at most 1000"))?);
                        forced = true;
                    }
                    k if in_flight_class(k).is_some() => {
                        let n = number()?;
                        if n == 0 || n > tuile_core::budget::spec::MAX_IN_FLIGHT {
                            return Err(format!(
                                "{key} is from 1 to {}, not {n}",
                                tuile_core::budget::spec::MAX_IN_FLIGHT
                            ));
                        }
                        if let Some(class) = in_flight_class(k) {
                            ask.in_flight[class] = Some(n);
                        }
                        forced = true;
                    }
                    "prediction" if *text == "context" => out.push(Command::Predict(None)),
                    k if tuile_camera::predict::QUERY_KEYS.contains(&k) => predict.set(k, text)?,
                    "line" => out.push(Command::BudgetLine(match *text {
                        "on" => true,
                        "off" => false,
                        _ => return Err(format!("line is on or off, not {text:?}")),
                    })),
                    "window_levels" => out.push(Command::BudgetWindow(WindowAsk::Levels(match *text {
                        "all" => false,
                        "issues" => true,
                        _ => return Err(format!("window_levels is all or issues, not {text:?}")),
                    }))),
                    "reservoir_level" => out.push(Command::BudgetWindow(WindowAsk::ReservoirLevel(
                        match *text {
                            "auto" => None,
                            n => Some(n.parse().map_err(|_| {
                                format!("reservoir_level is a level or auto, not {n:?}")
                            })?),
                        },
                    ))),
                    "window" => out.push(Command::BudgetWindow(match *text {
                        "on" => WindowAsk::Show(true),
                        "off" => WindowAsk::Show(false),
                        "instant" => WindowAsk::Cumulative(false),
                        "cumulative" => WindowAsk::Cumulative(true),
                        "reset" => WindowAsk::Reset,
                        "table" => WindowAsk::Tables(true),
                        "graph" => WindowAsk::Tables(false),
                        "reservoir" => WindowAsk::Reservoir(true),
                        _ => {
                            return Err(format!(
                                "window is on, off, instant, cumulative, reset, table, graph or \
                                 reservoir, not {text:?}"
                            ))
                        }
                    })),
                    _ => {
                        return Err(format!(
                            "budget takes spec=, margin=, horizon_ms=, speculation_slots=, \
                             in_flight_<class>=, line=, window=, window_levels=, reservoir_level=, prediction=context and the prediction's {}, not {key:?}",
                            tuile_camera::predict::QUERY_KEYS.join("=, ")
                        ))
                    }
                }
            }
            // Numbers alone override the interactive one.
            if ask.kind.is_none() && ask != BudgetAsk::default() {
                ask.kind = Some(tuile_core::budget::SpecKind::Interactive);
            }
            if !predict.is_empty() {
                out.push(Command::Predict(Some(predict)));
            }
            if forced {
                out.insert(0, Command::Budget(ask));
            }
            Ok(out)
        }
        "view" => {
            if pairs.is_empty() {
                return Err("view changes nothing: give freeze= or wireframe=".to_owned());
            }
            pairs
                .iter()
                .map(|(key, text)| {
                    if *key == "diagnostic" {
                        return crate::menu::DIAGNOSTICS
                            .iter()
                            .position(|name| name.eq_ignore_ascii_case(text))
                            .map(Command::Diagnostic)
                            .ok_or_else(|| {
                                format!(
                                    "diagnostic is one of {}, not {text:?}",
                                    crate::menu::DIAGNOSTICS.join(", ").to_lowercase()
                                )
                            });
                    }
                    if *key == "lighting" {
                        return match *text {
                            "on" => Ok(Command::Lighting(crate::lighting::Lighting::On)),
                            "off" => Ok(Command::Lighting(crate::lighting::Lighting::Off)),
                            _ => Err(format!("lighting is on or off, not {text:?}")),
                        };
                    }
                    if *key == "sea" {
                        return crate::sea::Sea::named(text).map(Command::Sea);
                    }
                    if *key == "survey-terrain" {
                        // A link names the whole of it, not one survey: the
                        // ids a chosen set holds are the Relief menu's, which
                        // switches them one at a time.
                        return match crate::survey_terrain::SurveyTerrain::named(text)? {
                            crate::survey_terrain::SurveyTerrain::Off => {
                                Ok(Command::Surveys(SurveyAsk::Off))
                            }
                            crate::survey_terrain::SurveyTerrain::Automatic => {
                                Ok(Command::Surveys(SurveyAsk::Automatic))
                            }
                            crate::survey_terrain::SurveyTerrain::Chosen(_) => {
                                Err("a link asks for a survey or none: \
                                 survey-terrain is automatic or off, and the \
                                 Relief menu is where one is chosen"
                                    .to_owned())
                            }
                        };
                    }
                    let on = match *text {
                        "on" => true,
                        "off" => false,
                        _ => return Err(format!("{key} is on or off, not {text:?}")),
                    };
                    match *key {
                        "freeze" => Ok(Command::Freeze(on)),
                        "wireframe" => Ok(Command::Wireframe(on)),
                        "labels" => Ok(Command::TileLabels(on)),
                        _ => Err(format!("unknown switch {key:?}")),
                    }
                })
                .collect()
        }
        "scene" => Ok(vec![Command::Scene(scene_ask(&pairs)?)]),
        _ => Err(format!("unknown command {name:?}")),
    }
}

/// The clock a `goto`'s `time`, `timeOffset` and `timeRate` say, read as
/// the flags read theirs — by the same parser — or the sentence that says
/// which is wrong.
fn retime(
    time: Option<&str>,
    offset: Option<&str>,
    rate: Option<&str>,
) -> Result<Option<Retime>, String> {
    let clock = |time| {
        ClockSettings::parse(time, offset, rate).map_err(|why| format!("goto's clock: {why}"))
    };
    match (time, offset, rate) {
        (None, None, None) => Ok(None),
        (None, Some(o), _) => Err(format!(
            "timeOffset={o} has nothing to be counted from: give time= \
             (now, sunset, sunrise or an RFC 3339 instant) beside it"
        )),
        (None, None, Some(_)) => Ok(Some(Retime::Rate(clock(None)?.rate))),
        (Some(t), _, _) => Ok(Some(Retime::Start(clock(Some(t))?))),
    }
}

/// Where a view's eye is, for the sun: what a sunset is the next one at.
fn place(view: &StartView) -> Geodetic {
    Geodetic {
        lon: view.lon.to_radians(),
        lat: view.lat.to_radians(),
        height: view.altitude,
    }
}

/// The clock a `goto` leaves behind, from `clock` at `wall` (Unix seconds):
/// `clock` itself when the link said no time; started again at `to` — the
/// view the link leads to, not the one it leaves — when it said one.
pub(crate) fn retimed(
    clock: SceneClock,
    time: Option<Retime>,
    to: &StartView,
    wall: f64,
) -> SceneClock {
    match time {
        None => clock,
        Some(Retime::Start(settings)) => settings.start(wall, place(to)),
        Some(Retime::Rate(rate)) => {
            let mut clock = clock;
            clock.set_rate(rate, wall);
            clock
        }
    }
}

/// A camera as the five numbers the flags and the URLs speak in.
pub(crate) fn view_of(camera: &GlobeCamera) -> StartView {
    let eye = ecef_to_geodetic(camera.position);
    StartView {
        lon: eye.lon.to_degrees(),
        lat: eye.lat.to_degrees(),
        altitude: eye.height,
        heading: tidy_heading(camera.heading().to_degrees()),
        pitch: camera.pitch().to_degrees(),
    }
}

/// North is 0, not 1.5e-14 and not 359.99999999: a heading within a billionth
/// of a degree of a full turn is the rounding of a view looking north, and a
/// script comparing it to zero should find zero.
fn tidy_heading(degrees: f64) -> f64 {
    if !(1e-9..=360.0 - 1e-9).contains(&degrees) {
        0.0
    } else {
        degrees
    }
}

/// Puts the eye where `goto` says, keeping the present value of whatever it
/// leaves out. A jump, not a glide: see [`jump`].
pub(crate) fn go(controller: &mut CameraController, goto: Goto) {
    jump(controller, destination(controller, goto).camera());
}

/// The view `goto` names from where the eye now is: what it leaves out keeps
/// its present value.
pub(crate) fn destination(controller: &CameraController, goto: Goto) -> StartView {
    let now = view_of(controller.target());
    StartView {
        lon: goto.lon.unwrap_or(now.lon),
        lat: goto.lat.unwrap_or(now.lat),
        altitude: goto.altitude.unwrap_or(now.altitude),
        heading: goto.heading.unwrap_or(now.heading),
        pitch: goto.pitch.unwrap_or(now.pitch),
    }
}

/// The URL that brings a viewer back to this view: a bookmark, and the
/// `view url` a script reads.
///
/// Seven decimals of a degree is a centimetre on the ground, a centimetre of
/// altitude and a thousandth of a degree of attitude are below anything a
/// screen shows; more digits would only make the link longer.
pub(crate) fn link(view: &StartView) -> String {
    format!(
        "{}://goto?lon={:.7}&lat={:.7}&altitude={:.2}&heading={:.3}&pitch={:.3}",
        scheme(),
        view.lon,
        view.lat,
        view.altitude,
        // A heading a hair under a full turn prints as 360.000, which is out
        // of nobody's bounds but reads oddly; it is north.
        if view.heading > 359.9995 {
            0.0
        } else {
            view.heading
        },
        view.pitch
    )
}

/// [`link`], with the scene's clock: the URL that brings back this view at
/// this moment — what `C` copies and a script's `view url` reads.
///
/// Counted from the sunset or the sunrise nearest the instant, at this
/// view's place, when the clock was started from one
/// ([`crate::menu::Clock::event`]): `time=sunset&timeOffset=-12m` brings
/// back twelve minutes before sunset on whatever day it is opened. As the
/// instant otherwise. `timeRate` when the clock does not run in real time.
///
/// The view kept for the next session is [`link`], without it: a session
/// opens on the present, wherever the last one left the clock.
pub(crate) fn link_at(view: &StartView, clock: &crate::menu::Clock) -> String {
    let settings = ClockSettings::of_instant(clock.instant, clock.rate, clock.event, place(view));
    let (time, offset, rate) = settings.texts();
    let mut url = format!("{}&time={time}", link(view));
    if let Some(offset) = offset {
        url.push_str(&format!("&timeOffset={offset}"));
    }
    if let Some(rate) = rate {
        url.push_str(&format!("&timeRate={rate}"));
    }
    url
}

/// Turns the view north-up about the ground point at the centre of the screen.
///
/// That point, its distance from the eye and the tilt all stay as they are —
/// the picture pivots, it does not travel. Unlike a drag of the compass ring,
/// which turns the view about the eye, it turns about that point, by exactly
/// the heading there is to lose, the short way round.
///
/// Done in a few passes rather than one. The gesture turns about the vertical
/// *at the centre of the screen*, the heading is read against north *at the
/// eye*, and on a globe those two norths are not parallel: seen from high up
/// and tilted, one turn by the heading leaves a residue of a few degrees (the
/// convergence of the meridians between the two points). Each pass removes the
/// heading that is left, and the residue shrinks geometrically: a handful of
/// passes near the ground, a few dozen from orbit with the horizon in frame.
/// The loop stops when there is nothing left to remove, and is bounded so that
/// a view it cannot converge on — there is none known — costs microseconds,
/// not a hang.
///
/// Acts on the gesture target, like every gesture: the eye eases there over
/// the controller's usual settle time, so the turn is a short swing and not a
/// cut.
pub(crate) fn north_up(controller: &mut CameraController, viewport: (f64, f64)) {
    for _ in 0..64 {
        let heading = controller.target().heading();
        // Signed, in (-π, π]: 350° is ten degrees to undo, not three hundred
        // and fifty.
        let remaining = if heading > PI { heading - TAU } else { heading };
        if remaining.abs() < 1e-13 {
            break;
        }
        // The gesture turns counter-clockwise for a positive angle and
        // headings count clockwise, so turning *by* the heading removes it.
        controller.orbit_heading(remaining, viewport);
    }
}

/// Puts the eye at `camera` outright: no easing, nothing kept of where it was.
///
/// A jump across a country is not a gesture, and easing it would drag the eye
/// through the planet in a straight line. The controller is rebuilt rather
/// than patched because its gesture target is private — and that is right: a
/// target left behind would pull the eye straight back. The floor, the
/// ceiling and the relief the floor is measured against carry over, so a
/// goto beyond the ceiling lands at it.
pub(crate) fn jump(controller: &mut CameraController, camera: GlobeCamera) {
    let mut moved = CameraController::new(camera)
        .with_min_altitude(controller.min_altitude)
        .with_max_altitude(controller.max_altitude);
    if let Some(ground) = controller.ground() {
        moved = moved.with_ground(ground.clone());
    }
    *controller = moved;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three_layers() -> Vec<crate::embed::ImageryChoice> {
        vec![
            crate::embed::ImageryChoice::new("aerial", "Aerial", 2, ""),
            crate::embed::ImageryChoice::new("labels", "Aerial with labels", 3, ""),
            crate::embed::ImageryChoice::new("satellite", "Satellite", 9, ""),
        ]
    }

    /// A layer is named the same way wherever it is named — by its key or by
    /// its name, in any case — and a name that is not on the host's list is
    /// refused with the list.
    #[test]
    fn a_layer_is_found_by_key_or_by_name() {
        let layers = three_layers();
        for (text, index) in [
            ("aerial", 0),
            ("AERIAL", 0),
            ("labels", 1),
            ("aerial with labels", 1),
            (" Satellite ", 2),
        ] {
            assert_eq!(layer_named(&layers, text), Ok(index), "{text:?}");
        }
        let refused = layer_named(&layers, "road").expect_err("not a layer");
        assert!(refused.contains("aerial, labels, satellite"), "{refused}");
        assert!(layer_named(&[], "aerial").is_err());
    }

    /// A layer that stands for a catalogue entry's map is found by that
    /// entry's id too: a scene or a link that named the entry still opens
    /// the map, listed once.
    #[test]
    fn a_layer_is_found_by_the_entry_it_stands_for() {
        let mut layers = three_layers();
        layers[1] = layers[1].clone().same_map_as("example.labelled");
        assert_eq!(layer_named(&layers, "example.labelled"), Ok(1));
        assert_eq!(layer_named(&layers, "Example.Labelled"), Ok(1));
    }

    /// `snapshot` saves the picture, and takes nothing: a URL from outside
    /// does not choose where a file goes.
    #[test]
    fn a_snapshot_url_saves_the_picture() {
        assert_eq!(parse_url("tuile://snapshot"), Ok(vec![Command::Snapshot]));
        assert_eq!(parse_url("TUILE:snapshot/"), Ok(vec![Command::Snapshot]));
        assert!(parse_url("tuile://snapshot?folder=/etc").is_err());
    }

    /// `scene` plays, pauses and moves a played scene along; what it does
    /// not say stays as it is, and it must say something.
    #[test]
    fn a_scene_url_plays_pauses_and_moves_the_scene() {
        let ask = |playing, at_s| Ok(vec![Command::Scene(SceneAsk { playing, at_s })]);
        assert_eq!(
            parse_url("tuile://scene?playing=off"),
            ask(Some(false), None)
        );
        assert_eq!(
            parse_url("tuile://scene?playing=on&at=12.5"),
            ask(Some(true), Some(12.5))
        );
        assert_eq!(parse_url("tuile://scene?at=0"), ask(None, Some(0.0)));
        for refused in [
            "tuile://scene",
            "tuile://scene?playing=yes",
            "tuile://scene?at=-1",
            "tuile://scene?at=soon",
            "tuile://scene?speed=2",
        ] {
            assert!(parse_url(refused).is_err(), "{refused}");
        }
    }

    /// The imagery URL names one of the host's layers, or the next one, and
    /// nothing else: the list is the whole of what it can ask for.
    #[test]
    fn an_imagery_url_picks_among_the_hosts_layers() {
        let layers = three_layers();
        let read = |url: &str| parse_url_among(url, &layers);
        assert_eq!(
            read("tuile://imagery?name=labels"),
            Ok(vec![Command::Imagery(1)])
        );
        assert_eq!(
            read("tuile://imagery?name=Satellite"),
            Ok(vec![Command::Imagery(2)])
        );
        assert_eq!(
            read("tuile://imagery?name=next"),
            Ok(vec![Command::NextImagery])
        );
        for bad in [
            "tuile://imagery",
            "tuile://imagery?name=road",
            "tuile://imagery?name=",
            "tuile://imagery?layer=labels",
            "tuile://imagery?name=labels&name=aerial",
            "tuile://imagery?name=labels&freeze=on",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
        // With no list there is no layer to name: the same URL is refused.
        assert!(parse_url("tuile://imagery?name=labels").is_err());
        // And the rest of the vocabulary is untouched by the list.
        assert_eq!(read("tuile://north"), Ok(vec![Command::NorthUp]));
    }

    const VIEWPORT: (f64, f64) = (1280.0, 800.0);
    const CENTRE: (f64, f64) = (640.0, 400.0);

    fn controller(view: StartView) -> CameraController {
        CameraController::new(view.camera())
    }

    /// What north-up must leave alone, read off the settled camera.
    struct Framing {
        centre: glam::DVec3,
        range: f64,
        pitch: f64,
    }

    fn framing(controller: &mut CameraController) -> Framing {
        controller.update(1.0);
        let centre = controller
            .pick(CENTRE, VIEWPORT)
            .expect("the view is aimed at the ground");
        Framing {
            centre,
            range: (controller.camera.position - centre).length(),
            pitch: controller.camera.pitch(),
        }
    }

    /// From every quarter, low and tilted, high and tilted, and straight down:
    /// afterwards north is up, and the framing has not moved.
    ///
    /// Tolerances. Heading: 1e-9°. Centre and range: a millimetre — they are
    /// exactly preserved by a rotation about an axis through the centre, so
    /// this is rounding. Pitch: half a degree, and that one is not rounding.
    /// [`CameraController::orbit_heading`] turns about the *geocentric* vertical
    /// of the pivot, pitch is read against the *geodetic* vertical at the eye,
    /// and at mid latitudes those differ by a fifth of a degree: a half turn
    /// shows up to twice that as tilt (0.32° measured at 52° north); the bound
    /// is here so that it cannot quietly grow.
    #[test]
    fn north_up_zeroes_the_heading_and_keeps_the_centre_the_range_and_the_tilt() {
        for (heading, pitch, altitude) in [
            (135.0, 30.0, 1200.0),
            (200.0, 30.0, 1200.0),
            (-90.0, 55.0, 40_000.0),
            (359.0, 20.0, 300_000.0),
            (77.0, 90.0, 2_000_000.0),
            (180.0, 45.0, 5000.0),
        ] {
            let mut c = controller(StartView {
                lon: -2.86,
                lat: 52.51,
                altitude,
                heading,
                pitch,
            });
            let before = framing(&mut c);
            north_up(&mut c, VIEWPORT);
            let after = framing(&mut c);

            let case = format!("heading {heading}, pitch {pitch}, altitude {altitude}");
            let heading_left = (c.camera.heading().to_degrees() + 180.0).rem_euclid(360.0) - 180.0;
            assert!(heading_left.abs() < 1e-9, "{case}: {heading_left}° left");
            assert!(
                (after.centre - before.centre).length() < 1e-3,
                "{case}: the centre moved {} m",
                (after.centre - before.centre).length()
            );
            assert!(
                (after.range - before.range).abs() < 1e-3,
                "{case}: the range changed by {} m",
                after.range - before.range
            );
            assert!(
                (after.pitch - before.pitch).to_degrees().abs() < 0.5,
                "{case}: the pitch changed by {}°",
                (after.pitch - before.pitch).to_degrees()
            );
        }
    }

    #[test]
    fn north_up_on_a_view_already_north_up_changes_nothing() {
        let mut c = controller(StartView::default());
        let before = *c.target();
        north_up(&mut c, VIEWPORT);
        assert_eq!(c.target().position, before.position);
        assert_eq!(c.target().direction, before.direction);
        assert_eq!(c.target().up, before.up);
    }

    /// The guarantee that `tuile://goto` and north-up put the camera where
    /// they did before the gestures' turns were changed: eye, look and up,
    /// read before that change.
    #[test]
    fn goto_and_north_up_give_the_same_camera_states() {
        let mut c = controller(StartView::default());
        let mut got = Vec::new();
        for url in [
            "tuile://goto?lon=-2.86&lat=52.51&altitude=1200&heading=135&pitch=30",
            "tuile://goto?lon=6.86&lat=45.83&altitude=40000&heading=-90&pitch=55",
            "tuile://goto?heading=200",
        ] {
            let Ok(commands) = parse_url(url) else {
                panic!("{url} is refused");
            };
            let [Command::Goto(goto)] = commands.as_slice() else {
                panic!("{url} is no goto");
            };
            go(&mut c, *goto);
            c.advance(1.0 / 60.0);
            got.push(state(&c.camera));
            north_up(&mut c, VIEWPORT);
            c.update(1.0);
            got.push(state(&c.camera));
        }
        let wanted: [[f64; 9]; 6] = [
            [
                3885970.961706801,
                -194135.01098292856,
                5038494.070295003,
                0.2119098710233886,
                0.602549561474582,
                -0.7694337089896957,
                0.8242481178920904,
                0.3128165954982468,
                0.47197544187408014,
            ],
            [
                3888856.788294035,
                -192806.3386868539,
                5036332.648528113,
                -0.9901787288847896,
                0.049092251464910586,
                0.13090468177345338,
                0.13074406646640907,
                -0.006482653334269894,
                0.9913949587775679,
            ],
            [
                4447693.679873078,
                535079.7934744043,
                4580792.540638966,
                -0.4981803351035238,
                -0.6376458810462541,
                -0.5875577283134714,
                0.49464350157762554,
                -0.7655505758631194,
                0.41141235049846536,
            ],
            [
                4471095.719659706,
                509336.3841246344,
                4561035.137680071,
                -0.976689390224128,
                -0.11126208733181292,
                -0.18357173787429493,
                -0.1823920885240639,
                -0.020777607899415074,
                0.9830063158768656,
            ],
            [
                4471095.719659705,
                509336.3841246344,
                4561035.1376800705,
                -0.1650247411151406,
                -0.2162386576087191,
                -0.9622929272188693,
                0.9768206319130645,
                -0.17070433002468777,
                -0.12915682242833196,
            ],
            [
                4510877.099660963,
                504108.65261401306,
                4522539.825522648,
                -0.9784478965739322,
                -0.10934548645361647,
                -0.17516643023784484,
                -0.17408364562886458,
                -0.01944640507402684,
                0.9845388370472039,
            ],
        ];
        assert_eq!(got.len(), wanted.len(), "{got:?}");
        for (i, (g, w)) in got.iter().zip(&wanted).enumerate() {
            for k in 0..9 {
                // Metres for the eye, units for the two axes.
                let within = if k < 3 { 1e-6 } else { 1e-12 };
                assert!((g[k] - w[k]).abs() < within, "state {i}: {g:?} not {w:?}");
            }
        }
    }

    fn state(c: &GlobeCamera) -> [f64; 9] {
        let [p, d, u] = [c.position, c.direction, c.up].map(|v| v.to_array());
        [p[0], p[1], p[2], d[0], d[1], d[2], u[0], u[1], u[2]]
    }

    /// A jump leaves nothing behind to ease back to, and keeps the floor.
    #[test]
    fn a_jump_moves_the_eye_and_its_target_together_and_keeps_the_floor() {
        let mut c = controller(StartView::default()).with_min_altitude(7.0);
        c.zoom(3.0, CENTRE, VIEWPORT);
        let there = StartView {
            lon: 10.0,
            lat: -20.0,
            altitude: 9000.0,
            heading: 40.0,
            pitch: 60.0,
        }
        .camera();
        jump(&mut c, there);
        assert_eq!(c.camera.position, there.position);
        assert_eq!(c.target().position, there.position);
        assert_eq!(c.target().direction, there.direction);
        assert_eq!(c.min_altitude, 7.0);
        // And it stays there: easing has nowhere else to go.
        c.update(1.0);
        assert!((c.camera.position - there.position).length() < 1e-6);
    }

    fn one(url: &str) -> Command {
        let parsed = parse_url(url);
        let Ok([command]) = parsed.as_deref() else {
            unreachable!("{url:?} should carry one command, got {parsed:?}");
        };
        *command
    }

    #[test]
    fn a_full_goto_reads_every_parameter() {
        assert_eq!(
            one("tuile://goto?lon=-2.86&lat=52.51&altitude=1200&heading=0&pitch=30"),
            Command::Goto(Goto {
                lon: Some(-2.86),
                lat: Some(52.51),
                altitude: Some(1200.0),
                heading: Some(0.0),
                pitch: Some(30.0),
                seconds: None,
                time: None,
            })
        );
    }

    /// The example the documentation gives: the Pic du Midi, half an hour
    /// before sunset, an hour of the scene every two minutes.
    const SUNSET: &str = "tuile://goto?lon=0.1418&lat=42.9365&altitude=3100&heading=290\
                          &pitch=0&time=sunset&timeOffset=-30m&timeRate=30";

    /// A goto's clock is read by the flags' parser: the keywords, an
    /// instant, an offset and a rate; a bad value refuses the whole link and
    /// says which one; an offset with nothing to count from is refused.
    #[test]
    fn a_goto_reads_the_clock_as_the_flags_do() {
        let Command::Goto(goto) = one(SUNSET) else {
            unreachable!("a goto");
        };
        assert_eq!(goto.lon, Some(0.1418));
        assert_eq!(
            goto.time,
            Some(Retime::Start(
                ClockSettings::parse(Some("sunset"), Some("-30m"), Some("30")).unwrap()
            ))
        );
        let time = |url: &str| match one(url) {
            Command::Goto(goto) => goto.time,
            other => unreachable!("{other:?}"),
        };
        let start = |time, offset, rate| {
            Some(Retime::Start(
                ClockSettings::parse(time, offset, rate).unwrap(),
            ))
        };
        assert_eq!(
            time("tuile://goto?lat=1&time=sunrise"),
            start(Some("sunrise"), None, None)
        );
        assert_eq!(
            time("tuile://goto?lat=1&time=now&timeOffset=-3h30m"),
            start(Some("now"), Some("-3h30m"), None)
        );
        assert_eq!(
            time("tuile://goto?lat=1&time=2026-06-21T19:42:00Z&timeRate=-1"),
            start(Some("2026-06-21T19:42:00Z"), None, Some("-1"))
        );
        // A rate alone keeps the instant; a clock alone does not move the eye.
        assert_eq!(
            time("tuile://goto?lat=1&timeRate=0"),
            Some(Retime::Rate(0.0))
        );
        let Command::Goto(only_when) = one("tuile://goto?time=sunset") else {
            unreachable!("a goto");
        };
        assert!(!only_when.says_where());
        // No time, no clock.
        assert_eq!(time("tuile://goto?lon=2&lat=46"), None);

        for (url, says) in [
            ("tuile://goto?lat=1&time=teatime", "RFC 3339"),
            ("tuile://goto?lat=1&time=sunset&timeOffset=soon", "duration"),
            ("tuile://goto?lat=1&time=sunset&timeRate=fast", "time rate"),
            ("tuile://goto?lat=1&time=sunset&timeRate=nan", "time rate"),
            ("tuile://goto?lat=1&timeOffset=-30m", "counted from"),
            ("tuile://goto?lat=1&time=now&time=sunset", "twice"),
            ("tuile://goto?lat=1&time=", "RFC 3339"),
        ] {
            let why = parse_url(url).expect_err(url);
            assert!(why.contains(says), "{url}: {why}");
        }
    }

    fn pic() -> StartView {
        StartView {
            lon: 0.1418,
            lat: 42.9365,
            altitude: 3100.0,
            heading: 290.0,
            pitch: 0.0,
        }
    }

    /// `time=sunset` is the sunset where the link leads, not where the eye
    /// was: from the Pic du Midi, a link to Tokyo is lit for Tokyo's sunset,
    /// some eight hours earlier.
    #[test]
    fn a_sunset_is_the_one_where_the_link_leads() {
        let wall = tuile_atmosphere::clock::parse_rfc3339("2026-06-21T00:00:00Z").unwrap();
        let mut c = controller(pic());
        let Command::Goto(goto) =
            one("tuile://goto?lon=139.6917&lat=35.6895&altitude=3000&time=sunset&timeOffset=-30m")
        else {
            unreachable!("a goto");
        };
        let to = destination(&c, goto);
        go(&mut c, goto);
        let clock = retimed(SceneClock::real_time(wall), goto.time, &to, wall);
        let sunset_at = |view: &StartView| {
            tuile_atmosphere::Sun::next_sunset(wall, place(view)).expect("the sun sets")
        };
        let tokyo = sunset_at(&view_of(&c.camera));
        assert!((clock.at(wall) - (tokyo - 1800.0)).abs() < 1.0);
        assert!(
            (sunset_at(&pic()) - tokyo) > 6.0 * 3600.0,
            "two sunsets apart"
        );
        // And it runs at the link's rate: real time, as it did not say.
        assert_eq!(clock.rate(), 1.0);
    }

    /// A link without `time` leaves the clock as it was — instant, rate,
    /// pause and all; `timeRate` alone keeps the instant.
    #[test]
    fn a_goto_without_time_leaves_the_clock_alone() {
        let wall = 1_790_000_000.0;
        let mut clock = SceneClock::real_time(wall - 100.0);
        clock.set_rate(60.0, wall - 50.0);
        clock.pause(wall - 10.0);
        let Command::Goto(goto) = one("tuile://goto?lon=139.69&lat=35.69") else {
            unreachable!("a goto");
        };
        assert_eq!(retimed(clock, goto.time, &pic(), wall), clock);
        let Command::Goto(rate) = one("tuile://goto?lat=1&timeRate=10") else {
            unreachable!("a goto");
        };
        let after = retimed(clock, rate.time, &pic(), wall);
        assert_eq!(after.at(wall), clock.at(wall));
        assert_eq!(after.rate(), 10.0);
    }

    /// The link `C` copies brings back the view and the clock: twelve
    /// minutes before the sunset it was counted from, at its rate; and an
    /// absolute instant when the clock was started from none.
    #[test]
    fn the_link_with_its_clock_leads_back_to_the_view_and_the_moment() {
        let noon = tuile_atmosphere::clock::parse_rfc3339("2026-06-21T12:00:00Z").unwrap();
        let view = pic();
        let sunset = tuile_atmosphere::Sun::next_sunset(noon, place(&view)).unwrap();
        let instant = (sunset - 720.0).round();
        let from_sunset = crate::menu::Clock {
            instant,
            rate: 30.0,
            resume: 30.0,
            event: Some(tuile_atmosphere::Event::Sunset),
        };
        let url = link_at(&view, &from_sunset);
        assert!(url.contains("&time=sunset&timeOffset=-1"), "{url}");
        assert!(url.ends_with("&timeRate=30"), "{url}");
        // Twelve minutes before it, to the second the ephemeris finds the
        // sunset to.
        let offset = url
            .split("timeOffset=")
            .nth(1)
            .and_then(|rest| rest.split('&').next())
            .expect("an offset");
        let offset = tuile_atmosphere::clock::parse_duration(offset).unwrap();
        assert!((offset + 720.0).abs() <= 2.0, "{url}");
        let absolute = link_at(
            &view,
            &crate::menu::Clock {
                event: None,
                rate: 1.0,
                ..from_sunset
            },
        );
        assert!(absolute.contains("&time=2026-06-21T"), "{absolute}");
        assert!(!absolute.contains("timeRate"), "{absolute}");

        for (url, rate) in [(url, 30.0), (absolute, 1.0)] {
            let Command::Goto(goto) = one(&url) else {
                unreachable!("a link is a goto");
            };
            let mut c = controller(StartView {
                lon: 139.69,
                lat: 35.69,
                altitude: 50_000.0,
                heading: 10.0,
                pitch: 45.0,
            });
            let to = destination(&c, goto);
            go(&mut c, goto);
            // Opened at noon on that day.
            let clock = retimed(SceneClock::real_time(noon), goto.time, &to, noon);
            assert!((clock.at(noon) - instant).abs() <= 2.0, "{url}");
            assert_eq!(clock.rate(), rate);
            let back = view_of(&c.camera);
            assert!((back.lon - view.lon).abs() < 1e-6, "{back:?}");
            assert!((back.lat - view.lat).abs() < 1e-6, "{back:?}");
            assert!((back.altitude - view.altitude).abs() < 1e-2, "{back:?}");
        }
    }

    /// `seconds=` makes a goto a glide; it is bounded, and alone it says
    /// nowhere.
    #[test]
    fn a_goto_with_seconds_is_a_glide() {
        assert_eq!(
            one("tuile://goto?lon=6.86&lat=45.83&seconds=2.5"),
            Command::Goto(Goto {
                lon: Some(6.86),
                lat: Some(45.83),
                seconds: Some(2.5),
                ..Goto::default()
            })
        );
        assert!(parse_url("tuile://goto?seconds=3").is_err());
        assert!(parse_url("tuile://goto?lat=1&seconds=61").is_err());
        assert!(parse_url("tuile://goto?lat=1&seconds=soon").is_err());
    }

    #[test]
    fn a_partial_goto_names_only_what_it_changes() {
        assert_eq!(
            one("TUILE:goto?heading=90"),
            Command::Goto(Goto {
                heading: Some(90.0),
                ..Goto::default()
            })
        );
    }

    /// A fallback specification at runtime: declared with its numbers,
    /// removed with `show=off`; a gap out of bounds is refused.
    #[test]
    fn a_fallback_is_declared_and_removed_by_url() {
        assert_eq!(
            one("tuile://fallback?gap=5&hysteresis=2"),
            Command::Fallback(Some((5, 2)))
        );
        assert_eq!(
            one("tuile://fallback?gap=4"),
            Command::Fallback(Some((4, 1)))
        );
        assert_eq!(one("tuile://fallback?show=off"), Command::Fallback(None));
        assert!(parse_url("tuile://fallback?gap=0").is_err());
        assert!(parse_url("tuile://fallback?layer=3").is_err());
    }

    #[test]
    fn the_bare_commands_and_the_switches_read() {
        assert_eq!(one("tuile://north"), Command::NorthUp);
        assert_eq!(one("tuile://north/"), Command::NorthUp);
        assert_eq!(one("tuile://here"), Command::Here);
        assert_eq!(
            parse_url("tuile://view?labels=on"),
            Ok(vec![Command::TileLabels(true)])
        );
        assert_eq!(
            parse_url("tuile://view?freeze=on&wireframe=off"),
            Ok(vec![Command::Freeze(true), Command::Wireframe(false)])
        );
    }

    /// Everything that is not a command is refused whole — and with the same
    /// bounds as the flags, because it is the same table.
    #[test]
    fn the_telemetry_switches_are_urls() {
        assert_eq!(
            parse_url("tuile://telemetry?metrics=off&profiling=on"),
            Ok(vec![Command::Metrics(false), Command::Profiling(true)])
        );
        for bad in [
            "tuile://telemetry",
            "tuile://telemetry?metrics=maybe",
            "tuile://telemetry?endpoint=https://elsewhere.example",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }

    /// The budget's diagnostic override and its line: a named
    /// specification with numbers, numbers alone over the interactive one,
    /// `auto` back to the context, the line alone; the rest refused.
    #[test]
    fn the_budget_override_is_a_url() {
        use tuile_core::budget::SpecKind;
        assert_eq!(
            parse_url("tuile://budget?spec=fpv&margin=300&line=on"),
            Ok(vec![
                Command::Budget(BudgetAsk {
                    kind: Some(SpecKind::Fpv),
                    margin: Some(300),
                    ..BudgetAsk::default()
                }),
                Command::BudgetLine(true),
            ])
        );
        assert_eq!(
            parse_url("tuile://budget?horizon_ms=1500"),
            Ok(vec![Command::Budget(BudgetAsk {
                kind: Some(SpecKind::Interactive),
                horizon_ms: Some(1500),
                ..BudgetAsk::default()
            })])
        );
        assert_eq!(
            parse_url("tuile://budget?spec=auto"),
            Ok(vec![Command::Budget(BudgetAsk::default())])
        );
        assert_eq!(
            parse_url("tuile://budget?line=off"),
            Ok(vec![Command::BudgetLine(false)])
        );
        for (text, ask) in [
            ("on", WindowAsk::Show(true)),
            ("off", WindowAsk::Show(false)),
            ("instant", WindowAsk::Cumulative(false)),
            ("cumulative", WindowAsk::Cumulative(true)),
            ("reset", WindowAsk::Reset),
            ("table", WindowAsk::Tables(true)),
            ("graph", WindowAsk::Tables(false)),
            ("reservoir", WindowAsk::Reservoir(true)),
        ] {
            assert_eq!(
                parse_url(&format!("tuile://budget?window={text}")),
                Ok(vec![Command::BudgetWindow(ask)])
            );
        }
        assert!(parse_url("tuile://budget?window=maybe").is_err());
        assert_eq!(
            parse_url("tuile://budget?reservoir_level=14"),
            Ok(vec![Command::BudgetWindow(WindowAsk::ReservoirLevel(
                Some(14)
            ))])
        );
        assert_eq!(
            parse_url("tuile://budget?reservoir_level=auto"),
            Ok(vec![Command::BudgetWindow(WindowAsk::ReservoirLevel(None))])
        );
        assert!(parse_url("tuile://budget?reservoir_level=deep").is_err());
        assert_eq!(
            parse_url("tuile://budget?window_levels=issues"),
            Ok(vec![Command::BudgetWindow(WindowAsk::Levels(true))])
        );
        assert_eq!(
            parse_url("tuile://budget?window_levels=all"),
            Ok(vec![Command::BudgetWindow(WindowAsk::Levels(false))])
        );
        assert!(parse_url("tuile://budget?window_levels=some").is_err());
        // The prediction's numbers, without forcing a specification.
        let Ok(asked) =
            parse_url("tuile://budget?horizons=250,500,1000,2000&coast_s=0.35&rate_decay_s=inf")
        else {
            panic!("refused");
        };
        let [Command::Predict(Some(p))] = asked.as_slice() else {
            panic!("{asked:?}");
        };
        assert_eq!(
            p.query(),
            "horizons=250,500,1000,2000&rate_decay_s=inf&coast_s=0.35"
        );
        assert_eq!(
            parse_url("tuile://budget?prediction=context"),
            Ok(vec![Command::Predict(None)])
        );
        assert!(parse_url("tuile://budget?coast_s=-1").is_err());
        assert!(parse_url("tuile://budget?horizons=0").is_err());
        for bad in [
            "tuile://budget",
            "tuile://budget?spec=warp",
            "tuile://budget?margin=lots",
            "tuile://budget?speculation_slots=70000",
            "tuile://budget?line=maybe",
            "tuile://budget?endpoint=x",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
        // The query the budget is given: the context's when nothing is
        // forced, said not to be an override.
        let (q, overridden) = BudgetAsk::default().query(SpecKind::Interactive);
        assert!(q.starts_with("spec=interactive&") && !overridden);
        let (q, overridden) = BudgetAsk {
            kind: Some(SpecKind::Fpv),
            margin: Some(300),
            ..BudgetAsk::default()
        }
        .query(SpecKind::Interactive);
        assert!(q.starts_with("spec=fpv&margin=300&") && overridden, "{q}");
        assert!(tuile_core::budget::Specification::from_query(&q).is_ok());
    }

    /// The network loads in flight of a class travel on the budget's link
    /// as its other numbers do: alone over the interactive specification,
    /// into the query the budget reads, a class left out keeping the
    /// profile's; 0, too large a number or an unknown class refused.
    #[test]
    fn the_loads_in_flight_are_a_budget_link() {
        use tuile_core::budget::{Class, PerClass, SpecKind, Specification};
        let mut in_flight = PerClass::splat(None);
        in_flight[Class::Drape] = Some(128);
        let ask = BudgetAsk {
            kind: Some(SpecKind::Interactive),
            in_flight,
            ..BudgetAsk::default()
        };
        assert_eq!(
            parse_url("tuile://budget?in_flight_drape=128"),
            Ok(vec![Command::Budget(ask)])
        );
        let (q, overridden) = ask.query(SpecKind::Interactive);
        assert!(q.contains("&in_flight_drape=128") && overridden, "{q}");
        let Ok(s) = Specification::from_query(&q) else {
            panic!("refused: {q}");
        };
        assert_eq!(s.params.max_in_flight, in_flight);
        assert!(!BudgetAsk::default()
            .query(SpecKind::Interactive)
            .0
            .contains("in_flight"));
        for bad in [
            "tuile://budget?in_flight_drape=0",
            "tuile://budget?in_flight_drape=65536",
            "tuile://budget?in_flight_drape=many",
            "tuile://budget?in_flight_road=4",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn what_is_malformed_unknown_or_out_of_range_carries_no_command() {
        // A perfectly good longitude, written with six hundred zeros: only
        // its length is wrong with it.
        let long = format!("tuile://goto?lon={}1", "0".repeat(LONGEST_URL + 100));
        for url in [
            "",
            "goto?lon=1",
            "https://goto?lon=1",
            "tuile://",
            "tuile://launch",
            // Was a command once; a script reads the view from the
            // application's properties now, and no file is written.
            "tuile://report",
            "tuile://goto",
            "tuile://goto?",
            "tuile://goto?lon",
            "tuile://goto?lon=",
            "tuile://goto?lon=west",
            "tuile://goto?lon=nan",
            "tuile://goto?lon=181",
            "tuile://goto?lat=-90.5",
            "tuile://goto?altitude=0",
            "tuile://goto?altitude=1e12",
            "tuile://goto?pitch=120",
            "tuile://goto?lon=1&lon=2",
            "tuile://goto?lon=1&zoom=3",
            // One good parameter does not carry a bad one through.
            "tuile://goto?lon=1&lat=500",
            "tuile://goto?file=/etc/passwd",
            "tuile://north?now=1",
            "tuile://view",
            "tuile://view?freeze=maybe",
            "tuile://view?shell=green",
            long.as_str(),
        ] {
            assert!(parse_url(url).is_err(), "{url:?} was taken for a command");
        }
    }

    /// A partial goto changes what it names and nothing else. Tolerances as
    /// for the flags: 1e-9° of position, a millimetre, and 1e-6° of attitude
    /// (heading and pitch are read back off the camera and put in again).
    #[test]
    fn a_goto_changes_what_it_names_and_keeps_the_rest() {
        let start = StartView {
            lon: 6.86,
            lat: 45.83,
            altitude: 6000.0,
            heading: 120.0,
            pitch: 25.0,
        };
        let mut c = controller(start);
        go(
            &mut c,
            Goto {
                lon: Some(-2.86),
                lat: Some(52.51),
                ..Goto::default()
            },
        );
        let there = view_of(&c.camera);
        assert!((there.lon - -2.86).abs() < 1e-9 && (there.lat - 52.51).abs() < 1e-9);
        assert!((there.altitude - 6000.0).abs() < 1e-3, "{there:?}");
        assert!((there.heading - 120.0).abs() < 1e-6, "{there:?}");
        assert!((there.pitch - 25.0).abs() < 1e-6, "{there:?}");

        go(
            &mut c,
            Goto {
                altitude: Some(900.0),
                pitch: Some(60.0),
                ..Goto::default()
            },
        );
        let turned = view_of(&c.camera);
        assert!((turned.lon - -2.86).abs() < 1e-9 && (turned.lat - 52.51).abs() < 1e-9);
        assert!((turned.altitude - 900.0).abs() < 1e-3, "{turned:?}");
        assert!((turned.heading - 120.0).abs() < 1e-6, "{turned:?}");
        assert!((turned.pitch - 60.0).abs() < 1e-6, "{turned:?}");
    }

    #[test]
    fn a_view_looking_north_reads_a_heading_of_exactly_zero() {
        // Straight down, where the heading comes off the camera's own up and
        // carries the last bit of a sine.
        assert_eq!(view_of(&StartView::default().camera()).heading, 0.0);
        assert_eq!(tidy_heading(359.999_999_999_9), 0.0);
        // What an eased camera actually reads when it has settled on north.
        assert_eq!(tidy_heading(1.47e-14), 0.0);
        assert_eq!(tidy_heading(359.99), 359.99);
        assert_eq!(tidy_heading(0.01), 0.01);
    }

    /// The link a view prints is a command that returns to it: to a
    /// centimetre, and a thousandth of a degree of attitude.
    #[test]
    fn the_link_to_a_view_leads_back_to_it() {
        for view in [
            StartView::default(),
            StartView {
                lon: -2.8612345,
                lat: 52.5198765,
                altitude: 1234.56,
                heading: 359.99999,
                pitch: 31.25,
            },
        ] {
            let Command::Goto(goto) = one(&link(&view)) else {
                unreachable!("a link is a goto");
            };
            let mut c = controller(StartView {
                lon: 100.0,
                lat: -10.0,
                altitude: 50_000.0,
                heading: 200.0,
                pitch: 45.0,
            });
            go(&mut c, goto);
            let back = view_of(&c.camera);
            assert!((back.lon - view.lon).abs() < 1e-6, "{back:?}");
            assert!((back.lat - view.lat).abs() < 1e-6, "{back:?}");
            assert!((back.altitude - view.altitude).abs() < 1e-2, "{back:?}");
            let turn = (back.heading - view.heading + 180.0).rem_euclid(360.0) - 180.0;
            assert!(turn.abs() < 1e-3, "{back:?}");
            assert!((back.pitch - view.pitch).abs() < 1e-3, "{back:?}");
        }
    }

    /// A goto past the ceiling lands at it, over the place it named; a
    /// goto under it is untouched; the controller's own ceiling survives
    /// the jump.
    #[test]
    fn a_goto_beyond_the_ceiling_is_held_to_it() {
        let mut c = controller(StartView::default()).with_max_altitude(5_000_000.0);
        let Command::Goto(goto) = one("tuile://goto?lon=139.69&lat=35.69&altitude=9e7&pitch=90")
        else {
            unreachable!("a goto");
        };
        go(&mut c, goto);
        let there = view_of(&c.camera);
        assert!((there.altitude - 5_000_000.0).abs() < 1e-3, "{there:?}");
        assert!((there.lon - 139.69).abs() < 1e-9 && (there.lat - 35.69).abs() < 1e-9);
        assert_eq!(c.max_altitude, 5_000_000.0);
        go(
            &mut c,
            Goto {
                altitude: Some(3_000.0),
                ..Goto::default()
            },
        );
        assert!((view_of(&c.camera).altitude - 3_000.0).abs() < 1e-3);
    }

    #[test]
    fn a_goto_from_numbers_is_held_to_the_same_bounds() {
        assert_eq!(
            Goto::from_numbers(&[("lat", 5.36), ("lon", -4.0)]),
            Ok(Goto {
                lon: Some(-4.0),
                lat: Some(5.36),
                ..Goto::default()
            })
        );
        for bad in [
            &[("lat", 95.0)][..],
            &[("lon", f64::NAN)],
            &[("altitude", 0.0)],
            &[("lon", 1.0), ("pitch", 91.0)],
            &[("zoom", 3.0)],
            &[],
        ] {
            assert!(Goto::from_numbers(bad).is_err(), "{bad:?}");
        }
    }

    /// A tileset is shown or hidden by its asset number, and nothing else
    /// reads as either.
    #[test]
    fn a_tileset_is_shown_or_hidden_by_url() {
        let url = |rest: &str| format!("{}://{rest}", scheme());
        assert_eq!(
            parse_url(&url("tileset?asset=2275207&show=off")),
            Ok(vec![Command::Tileset {
                asset: 2275207,
                on: false
            }])
        );
        assert_eq!(
            parse_url(&url("tileset?show=on&asset=7")),
            Ok(vec![Command::Tileset { asset: 7, on: true }])
        );
        assert_eq!(
            parse_url(&url("view?diagnostic=unlit")),
            Ok(vec![Command::Diagnostic(1)])
        );
        assert!(parse_url(&url("view?diagnostic=shiny")).is_err());
        assert_eq!(
            parse_url(&url("view?lighting=on")),
            Ok(vec![Command::Lighting(crate::lighting::Lighting::On)])
        );
        assert_eq!(
            parse_url(&url("view?lighting=off&diagnostic=normal")),
            Ok(vec![
                Command::Lighting(crate::lighting::Lighting::Off),
                Command::Diagnostic(0)
            ])
        );
        assert!(parse_url(&url("view?lighting=dim")).is_err());
        let sea = crate::sea::Sea::default();
        assert_eq!(
            parse_url(&url("view?sea=on")),
            Ok(vec![Command::Sea(sea.turned(true))])
        );
        assert_eq!(
            parse_url(&url("view?sea=off&lighting=on")),
            Ok(vec![
                Command::Sea(sea),
                Command::Lighting(crate::lighting::Lighting::On)
            ])
        );
        assert_eq!(
            parse_url(&url("view?sea=on,swell=3,wind=240")),
            Ok(vec![Command::Sea(crate::sea::Sea {
                drawn: true,
                swell: 3.0,
                wind_bearing_deg: 240.0
            })])
        );
        assert!(parse_url(&url("view?sea=rough")).is_err());
        assert_eq!(
            parse_url(&url("view?survey-terrain=automatic")),
            Ok(vec![Command::Surveys(SurveyAsk::Automatic)])
        );
        assert_eq!(
            parse_url(&url("view?survey-terrain=on")),
            Ok(vec![Command::Surveys(SurveyAsk::Automatic)])
        );
        assert_eq!(
            parse_url(&url("view?survey-terrain=off")),
            Ok(vec![Command::Surveys(SurveyAsk::Off)])
        );
        assert!(parse_url(&url("view?survey-terrain=,")).is_err());
        assert!(
            parse_url(&url("view?survey-terrain=fr.ign.lidar-hd")).is_err(),
            "a link does not name one survey: the menu switches them"
        );
        for wrong in [
            "tileset",
            "tileset?asset=7",
            "tileset?show=on",
            "tileset?asset=x&show=on",
            "tileset?asset=7&show=maybe",
            "tileset?asset=7&show=on&layer=2",
        ] {
            assert!(parse_url(&url(wrong)).is_err(), "{wrong}");
        }
    }

    /// The imagery compression is switched by its mode, the four names the
    /// flag and the settings page take, and nothing else reads as one.
    #[test]
    fn the_compression_is_switched_by_url() {
        use tuile_core::texels::BlockFormat;
        use tuile_wgpu::ImageryCompression;
        let url = |rest: &str| format!("{}://{rest}", scheme());
        for (mode, choice) in [
            ("off", ImageryCompression::Off),
            ("auto", ImageryCompression::Auto),
            ("AUTO", ImageryCompression::Auto),
            ("bc7", ImageryCompression::Format(BlockFormat::Bc7)),
            ("astc", ImageryCompression::Format(BlockFormat::Astc4x4)),
        ] {
            assert_eq!(
                parse_url(&url(&format!("compression?mode={mode}"))),
                Ok(vec![Command::Compression(choice)]),
                "{mode}"
            );
        }
        for wrong in [
            "compression",
            "compression?mode=etc2",
            "compression?mode=off&mode=auto",
            "compression?show=off",
        ] {
            assert!(parse_url(&url(wrong)).is_err(), "{wrong}");
        }
    }

    /// **A lens is named by its focal length, and any focal length at all.**
    ///
    /// The Lens menu names nine stops; a link names a number, because a link
    /// is how a racked framing is reproduced and a rack lands between stops
    /// (`docs/24-camera-lens.md` §5). Out of range is held at the end rather
    /// than refused — a lens is a physical thing with two ends, not a
    /// validated field.
    #[test]
    fn the_lens_is_racked_by_url() {
        let url = |rest: &str| format!("{}://{rest}", scheme());
        let lens = |rest: &str| match parse_url(&url(rest)) {
            Ok(commands) => match commands.as_slice() {
                [Command::Lens(lens)] => Ok(*lens),
                other => Err(format!("{other:?}")),
            },
            Err(why) => Err(why),
        };
        for (query, mm) in [
            ("lens?focal=85", 85.0),
            ("lens?focal=137.5", 137.5),
            ("lens?focal=14", 14.0),
            // The ends are held, not refused.
            ("lens?focal=100000", tuile_camera::optics::MAX_FOCAL_MM),
            ("lens?focal=0.01", tuile_camera::optics::MIN_FOCAL_MM),
        ] {
            let got = lens(query).expect(query);
            assert!(
                (got.focal_mm - mm).abs() < 0.01,
                "{query} gave {} mm",
                got.focal_mm
            );
        }
        // A link that says nothing changes nothing, and is told so.
        for wrong in ["lens", "lens?focal=wide", "lens?aperture=2.8"] {
            assert!(parse_url(&url(wrong)).is_err(), "{wrong}");
        }
    }
}
