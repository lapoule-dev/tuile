// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The menu bar, and the keys: one table for both.
//!
//! Everything the window's keys do, a menu item does, and the other way
//! round — and each ends in a [`Command`], the same values the steering URLs,
//! the scripts and the flags end in. The table is [`KEYS`] and [`layout`]:
//! plain data, read by the window's key handler and by the code that builds
//! the platform's menu, and held to each other by the tests below. A key
//! that exists only in the window, or an item whose key does something else
//! there, does not compile into a passing suite.
//!
//! # A key press and its menu item cannot act twice
//!
//! A menu item's key equivalent with no modifier is the same key the window
//! already handles, and which of the two the system delivers a press to — or
//! whether it delivers it to both — is the system's business. So the answer
//! is made not to matter. What a key or an item asks for is an [`Ask`]:
//! *toggle the wireframe*, *the next layer*. It becomes a command against the
//! state **as last published**, and the command is absolute: *wireframe on*,
//! *layer 2*. Two deliveries of one press are read against the same state —
//! it is published once a frame, and both arrive within one turn of the loop
//! — so they produce the same command twice, and doing an absolute thing
//! twice is doing it once.
//!
//! # The platform
//!
//! The menu itself is built with `muda`, the menu crate already in this
//! workspace's lock file, on macOS with the `application` feature. A page
//! builds the same table into menus that open from a button over the view
//! (`crate::web::menu`); a phone, the same way, into the system's own menus
//! (`handheld`), and a terminal into a panel of text (`tuile-terminal`).
//! Elsewhere there is no menu and
//! the keys are all there is.
//!
//! An entry added to [`layout`] is thereby on every viewer that has a menu.

use crate::embed::{ImageryChoice, SurveyChoice, TilesetChoice};
use crate::snapshot::Snapshot;
use crate::steer::Command;

/// The diagnostic views, in the order `D` cycles them, as a menu names them.
/// The same order as `app::DIAGNOSTICS`; a test holds the two together.
pub(crate) const DIAGNOSTICS: [&str; 9] = [
    "Normal", "Unlit", "Coverage", "Geometry", "Levels", "Lag", "Cap", "Sea", "Shadows",
];

/// What a key or a menu item asks for, before it is a command: relative
/// where a person thinks relatively.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    not(any(
        all(any(target_os = "macos", target_os = "ios"), feature = "application"),
        target_os = "android",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
pub(crate) enum Ask {
    /// Something that is already absolute.
    Do(Command),
    ToggleWireframe,
    ToggleFreeze,
    /// The budget's line over the view.
    ToggleBudgetLine,
    /// The budget window over the view, and its cumulative view.
    ToggleBudgetWindow,
    ToggleBudgetWindowCumulative,
    ToggleBudgetWindowTables,
    ToggleBudgetWindowIssues,
    ToggleBudgetWindowReservoir,
    /// A diagnostic override of the budget's specification; `None` back to
    /// the context's.
    BudgetSpec(Option<tuile_core::budget::SpecKind>),
    Diagnostic(usize),
    NextDiagnostic,
    Imagery(usize),
    NextImagery,
    /// The scene's clock moved by this many seconds.
    Shift(i32),
    /// The clock a step slower, or faster, along [`RATES`].
    Slower,
    Faster,
    /// The lens at this focal length, millimetres on the 35 mm still frame:
    /// one of [`crate::lens::STOPS`], the ones the menu names.
    Focal(f64),
    /// The lens racked a named stop wider, or longer
    /// ([`crate::lens::Lens::next_stop`]). Held down, the key repeats and
    /// the rack is continuous. With a fisheye on, it is the *field* these
    /// move, because a rack racks the lens in use (`crate::lens`).
    Wider,
    Longer,
    /// The mapping (L-8): one of the four fisheye mappings, or `None` for
    /// the rectilinear lens the globe has always had.
    Mapping(Option<crate::lens::Fisheye>),
    /// The fisheye's field of view at this many degrees: one of
    /// [`crate::lens::FIELD_STOPS`], the ones the menu names. A rectilinear
    /// lens has no field to set, so this puts a fisheye on.
    Field(f64),
    /// Where the image circle meets the frame.
    Circle(crate::lens::ImageCircle),
    /// The next mapping round the ring, rectilinear included
    /// ([`crate::lens::Lens::next_mapping`]) — `M`, as `I` goes round the
    /// imagery layers.
    NextMapping,
    /// Paused, or running again.
    Pause,
    /// The session recorded — camera, clocks, atmosphere and the pictures
    /// drawn — or the recording closed.
    ToggleRecording,
    /// The host's tileset of this asset number, the `index`th of the
    /// session's, drawn over the globe or not.
    ToggleTileset {
        index: usize,
        asset: i64,
    },
    /// The metrics sent to the configured collector, or not.
    ToggleMetrics,
    /// The CPU profiles taken and sent, or not.
    ToggleProfiling,
    /// The imagery held block-compressed on the GPU, or as RGBA8.
    ToggleCompression,
    /// The ground lit by the sun and seen through the air, or drawn as
    /// sampled (`crate::lighting`).
    ToggleLighting,
    /// The procedural sea drawn where the terrain says water, or the
    /// imagery there as it is (`crate::sea`).
    ToggleSea,
    /// The relief the globe stands on: the `index`th of the reliefs the
    /// session lists — a world relief in place of the host's own, or a
    /// national LiDAR survey laid over it — chosen, and whatever was chosen
    /// before dropped. **One at a time** (`crate::survey_terrain`); the globe
    /// is composed again around it, at once.
    Relief {
        index: usize,
        asset: i64,
    },
    /// The host's own relief, and nothing over it: what the Relief menu's
    /// first item asks for, and what dropping the relief chosen leaves.
    HostRelief,
    /// How far a tile's ground mesh may depart from the grid its source
    /// samples: one of the rungs the Relief menu offers
    /// (`crate::ground_mesh::OFFERED`). Kept, and the next session is the
    /// one built to it — unlike the relief itself, which is laid at once.
    GroundMesh(tuile_terrain::Simplification),
}

/// The rates the clock steps through, scene seconds a second: backwards an
/// hour a second to forwards an hour a second. Paused is not among them —
/// `P` is.
pub(crate) const RATES: [f64; 10] = [
    -3600.0, -600.0, -60.0, -10.0, -1.0, 1.0, 10.0, 60.0, 600.0, 3600.0,
];

/// The clock as last published: the scene's instant, its rate, the rate a
/// pause would run it at again, and the sunset or the sunrise it was started
/// from, if it was — what a link to the view counts its time from
/// ([`crate::steer::link_at`]).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Clock {
    pub instant: f64,
    pub rate: f64,
    pub resume: f64,
    pub event: Option<tuile_atmosphere::Event>,
}

/// As much of the published state as an [`Ask`] is read against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct State {
    pub wireframe: bool,
    pub frozen: bool,
    pub diagnostic: usize,
    /// The imagery layer being draped, and how many the host offers.
    pub layer: usize,
    pub layers: usize,
    pub clock: Clock,
    /// Whether the session is being recorded.
    pub recording: bool,
    /// Which of the session's 3D Tiles tilesets are drawn, a bit each by
    /// their order: bit 0 the first.
    pub tilesets: u32,
    /// Whether the metrics are sent, and the CPU profiles taken: the
    /// process's switches (`tuile_telemetry`).
    pub metrics: bool,
    pub profiling: bool,
    /// The budget's line shown; the specification an override forces.
    pub budget_line: bool,
    pub budget_spec: Option<tuile_core::budget::SpecKind>,
    /// The budget window shown, and on its cumulative view.
    pub budget_window: bool,
    pub budget_window_cumulative: bool,
    /// The budget window on its tables rather than its board.
    pub budget_window_tables: bool,
    /// The budget window listing only the levels with an issue.
    pub budget_window_issues: bool,
    /// The budget window on the preload reservoir rather than its board.
    pub budget_window_reservoir: bool,
    /// The imagery held compressed: any choice but off.
    pub compressed: bool,
    /// The ground lit (`crate::lighting`): off by default.
    pub lit: bool,
    /// The procedural sea (`crate::sea`): off by default.
    pub sea: crate::sea::Sea,
    /// The lens the camera is wearing (`crate::lens`): its focal length is
    /// the field of view in other units (L-1), so this is read off the
    /// camera and not stored twice.
    pub lens: crate::lens::Lens,
    /// Which relief the globe stands on: the place of the chosen one in the
    /// session's relief list, counted from one; **zero is the host's own**,
    /// which is how a session comes. One at a time
    /// (`crate::survey_terrain`), and of a relief not chosen nothing is
    /// resolved, selected or asked for.
    pub relief: usize,
    /// How far a tile's ground mesh may depart from the grid its source
    /// samples (`crate::ground_mesh`): a rung of the Relief menu, taking
    /// hold when the viewer next opens.
    pub ground_mesh: tuile_terrain::Simplification,
}

impl State {
    pub(crate) fn of(snapshot: &Snapshot, layers: usize) -> Self {
        Self {
            wireframe: snapshot.wireframe,
            frozen: snapshot.frozen,
            diagnostic: snapshot.diagnostic,
            layer: snapshot.layer,
            layers,
            clock: snapshot.clock,
            recording: snapshot.recording,
            tilesets: snapshot.tilesets,
            metrics: tuile_telemetry::metrics_on(),
            profiling: tuile_telemetry::profiling_on(),
            budget_line: snapshot.budget_line,
            budget_spec: snapshot.budget_spec,
            budget_window: snapshot.budget_window,
            budget_window_cumulative: snapshot.budget_window_cumulative,
            budget_window_tables: snapshot.budget_window_tables,
            budget_window_issues: snapshot.budget_window_issues,
            budget_window_reservoir: snapshot.budget_window_reservoir,
            compressed: snapshot.compression != tuile_wgpu::ImageryCompression::Off,
            lit: snapshot.lighting.is_on(),
            sea: snapshot.sea,
            lens: crate::lens::Lens {
                projection: snapshot.projection,
                ..crate::lens::Lens::of_fovy(snapshot.field_of_view.to_radians())
            },
            relief: snapshot.relief,
            ground_mesh: snapshot.ground_mesh,
        }
    }

    /// Whether the `index`th tileset is drawn.
    pub(crate) fn tileset_on(&self, index: usize) -> bool {
        index < 32 && self.tilesets & (1 << index) != 0
    }

    /// Whether the `index`th relief the session lists is the one the globe
    /// stands on.
    pub(crate) fn relief_is(&self, index: usize) -> bool {
        self.relief == index + 1
    }

    /// What the check marks show: the state without its clock, which moves
    /// every frame and marks nothing.
    #[cfg_attr(
        not(any(
            all(any(target_os = "macos", target_os = "ios"), feature = "application"),
            target_os = "android"
        )),
        allow(dead_code)
    )]
    pub(crate) fn marked(self) -> Self {
        Self {
            clock: Clock::default(),
            ..self
        }
    }
}

impl Ask {
    /// The command this is, in `now`. Always absolute — see the module.
    pub(crate) fn command(self, now: &State) -> Command {
        match self {
            Self::Do(command) => command,
            Self::ToggleWireframe => Command::Wireframe(!now.wireframe),
            Self::ToggleFreeze => Command::Freeze(!now.frozen),
            Self::ToggleBudgetLine => Command::BudgetLine(!now.budget_line),
            Self::ToggleBudgetWindow => {
                Command::BudgetWindow(crate::steer::WindowAsk::Show(!now.budget_window))
            }
            Self::ToggleBudgetWindowCumulative => Command::BudgetWindow(
                crate::steer::WindowAsk::Cumulative(!now.budget_window_cumulative),
            ),
            Self::ToggleBudgetWindowTables => {
                Command::BudgetWindow(crate::steer::WindowAsk::Tables(!now.budget_window_tables))
            }
            Self::ToggleBudgetWindowReservoir => Command::BudgetWindow(
                crate::steer::WindowAsk::Reservoir(!now.budget_window_reservoir),
            ),
            Self::ToggleBudgetWindowIssues => {
                Command::BudgetWindow(crate::steer::WindowAsk::Levels(!now.budget_window_issues))
            }
            Self::BudgetSpec(kind) => Command::Budget(crate::steer::BudgetAsk {
                kind,
                ..Default::default()
            }),
            Self::ToggleRecording => Command::Record(!now.recording),
            Self::ToggleTileset { index, asset } => Command::Tileset {
                asset,
                on: !now.tileset_on(index),
            },
            Self::ToggleMetrics => Command::Metrics(!now.metrics),
            Self::ToggleProfiling => Command::Profiling(!now.profiling),
            Self::ToggleCompression => Command::Compression(if now.compressed {
                tuile_wgpu::ImageryCompression::Off
            } else {
                tuile_wgpu::ImageryCompression::Auto
            }),
            Self::ToggleSea => Command::Sea(now.sea.turned(!now.sea.is_on())),
            // A choice, not a switch: clicking a relief chooses it, and
            // clicking the one already chosen leaves it chosen. Nothing here
            // is turned off — the Relief menu's first item is how a person
            // goes back to the host's own.
            Self::Relief { asset, .. } => {
                Command::Surveys(crate::steer::SurveyAsk::One { asset, on: true })
            }
            Self::HostRelief => Command::Surveys(crate::steer::SurveyAsk::Off),
            Self::GroundMesh(simplify) => Command::GroundMesh(simplify),
            Self::ToggleLighting => Command::Lighting(if now.lit {
                crate::lighting::Lighting::Off
            } else {
                crate::lighting::Lighting::On
            }),
            Self::Diagnostic(view) => Command::Diagnostic(view),
            Self::NextDiagnostic => Command::Diagnostic((now.diagnostic + 1) % DIAGNOSTICS.len()),
            Self::Imagery(layer) => Command::Imagery(layer),
            Self::NextImagery => Command::Imagery((now.layer + 1) % now.layers.max(1)),
            Self::Shift(seconds) => Command::Clock {
                instant: now.clock.instant + f64::from(seconds),
                rate: now.clock.rate,
            },
            Self::Slower | Self::Faster => {
                let rate = if now.clock.rate == 0.0 {
                    now.clock.resume
                } else {
                    now.clock.rate
                };
                let next = if self == Self::Faster {
                    RATES.iter().copied().find(|r| *r > rate)
                } else {
                    RATES.iter().rev().copied().find(|r| *r < rate)
                };
                Command::Clock {
                    instant: now.clock.instant,
                    rate: next.unwrap_or(rate),
                }
            }
            Self::Focal(mm) => Command::Lens(now.lens.at_focal_mm(mm)),
            Self::Wider => Command::Lens(now.lens.next_stop(false)),
            Self::Longer => Command::Lens(now.lens.next_stop(true)),
            Self::Mapping(mapping) => Command::Lens(now.lens.with_mapping(mapping)),
            Self::Field(deg) => Command::Lens(now.lens.at_field_deg(deg)),
            Self::Circle(circle) => Command::Lens(now.lens.with_circle(circle)),
            Self::NextMapping => Command::Lens(now.lens.next_mapping()),
            Self::Pause => Command::Clock {
                instant: now.clock.instant,
                rate: if now.clock.rate == 0.0 {
                    now.clock.resume
                } else {
                    0.0
                },
            },
        }
    }

    /// Whether an item asking this shows a check mark in `now`; `None` for
    /// an item that is an action and not a state.
    #[cfg_attr(
        not(any(
            all(any(target_os = "macos", target_os = "ios"), feature = "application"),
            target_os = "android",
            target_arch = "wasm32"
        )),
        allow(dead_code)
    )]
    pub(crate) fn checked(self, now: &State) -> Option<bool> {
        match self {
            Self::ToggleWireframe => Some(now.wireframe),
            Self::ToggleFreeze => Some(now.frozen),
            Self::ToggleBudgetLine => Some(now.budget_line),
            Self::ToggleBudgetWindow => Some(now.budget_window),
            Self::ToggleBudgetWindowCumulative => Some(now.budget_window_cumulative),
            Self::ToggleBudgetWindowTables => Some(now.budget_window_tables),
            Self::ToggleBudgetWindowIssues => Some(now.budget_window_issues),
            Self::ToggleBudgetWindowReservoir => Some(now.budget_window_reservoir),
            Self::BudgetSpec(kind) => Some(now.budget_spec == kind),
            Self::Diagnostic(view) => Some(now.diagnostic == view),
            Self::Imagery(layer) => Some(now.layer == layer),
            Self::Focal(mm) => Some(now.lens.at_stop(mm)),
            Self::Mapping(mapping) => Some(now.lens.mapping() == mapping),
            Self::Field(deg) => Some(now.lens.at_field(deg)),
            Self::Circle(circle) => Some(now.lens.circle() == circle),
            Self::Pause => Some(now.clock.rate == 0.0),
            Self::ToggleRecording => Some(now.recording),
            Self::ToggleTileset { index, .. } => Some(now.tileset_on(index)),
            Self::ToggleMetrics => Some(now.metrics),
            Self::ToggleProfiling => Some(now.profiling),
            Self::ToggleCompression => Some(now.compressed),
            Self::ToggleLighting => Some(now.lit),
            Self::ToggleSea => Some(now.sea.is_on()),
            Self::Relief { index, .. } => Some(now.relief_is(index)),
            Self::HostRelief => Some(now.relief == 0),
            Self::GroundMesh(simplify) => Some(now.ground_mesh == simplify),
            Self::Do(_)
            | Self::NextDiagnostic
            | Self::NextImagery
            | Self::Shift(_)
            | Self::Slower
            | Self::Faster
            | Self::Wider
            | Self::Longer
            | Self::NextMapping => None,
        }
    }
}

/// The letter keys. Lower case; the window reads a key without regard to
/// case.
pub(crate) const KEYS: [(char, Ask); 21] = [
    ('w', Ask::ToggleWireframe),
    ('f', Ask::ToggleFreeze),
    ('d', Ask::NextDiagnostic),
    ('n', Ask::Do(Command::NorthUp)),
    ('l', Ask::Do(Command::Here)),
    ('c', Ask::Do(Command::CopyLink)),
    ('v', Ask::Do(Command::PasteLink)),
    // S, as in snapshot.
    ('s', Ask::Do(Command::Snapshot)),
    ('i', Ask::NextImagery),
    // The scene's clock: J and K, then Y and U, side by side on every
    // layout that has letters where these are.
    ('j', Ask::Shift(-900)),
    ('k', Ask::Shift(900)),
    ('y', Ask::Shift(-3600)),
    ('u', Ask::Shift(3600)),
    ('e', Ask::Slower),
    ('r', Ask::Faster),
    ('p', Ask::Pause),
    ('t', Ask::Do(Command::ClockNow)),
    // O, as in "on the record": R was taken by the clock.
    ('o', Ask::ToggleRecording),
    // The lens: G and H, side by side on every layout that has letters
    // where these are, as J and K are. The field opens to the left and
    // closes to the right. Held down, the window repeats them and the rack
    // is continuous (`crate::lens`).
    ('g', Ask::Wider),
    ('h', Ask::Longer),
    // The mapping: M goes round the five, rectilinear included, as I goes
    // round the imagery layers. A mapping is a choice and not a rack, so it
    // steps rather than repeating (`crate::lens`).
    ('m', Ask::NextMapping),
];

/// What the key `c` asks for; `None` for a key that is not one of the
/// application's.
///
/// Letters only. The layers had the digits for a while, and lost them: a
/// digit is a different character on every keyboard layout that keeps its
/// digits under Shift, so the menu showed `&`, `é`, `"` beside the first
/// three layers and the window, which reads characters, answered to none of
/// them. A layer is an item of the Imagery menu, and `I` goes round them.
pub(crate) fn key(c: char) -> Option<Ask> {
    let c = c.to_ascii_lowercase();
    KEYS.iter().find(|(key, _)| *key == c).map(|(_, ask)| *ask)
}

/// One line of a menu.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(
    not(any(
        all(any(target_os = "macos", target_os = "ios"), feature = "application"),
        target_os = "android",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
pub(crate) enum Entry {
    Item {
        title: String,
        /// Boxed: a command can be large (the prediction's numbers), and a
        /// separator need not be as large as it.
        ask: Box<Ask>,
        /// The key that does the same in the window, shown beside the item.
        key: Option<char>,
    },
    Separator,
    /// A line that cannot be chosen, greyed: a layer listed with why it
    /// cannot be drawn.
    Note {
        title: String,
    },
}

/// The Relief menu: **one choice**, marked like the Imagery menu's layers.
///
/// The host's own relief first — what a session comes on, and what every
/// other choice lies over or replaces — then the world reliefs the host
/// lists, then the national LiDAR surveys, each group in the imagery menu's
/// order (by provider, then by what it is, then by name). One that cannot be
/// chosen is listed greyed with what it waits for, as a layer is.
///
/// `None` where the host offers nothing to choose between, as the 3D Tiles
/// section is absent where it offers no tileset.
///
/// **Never two at once.** A survey is read one box at a time from a service
/// that answers one request per terrain tile and refuses a flood, and two
/// surveys over one ground is two of those asked for every tile of it while
/// only one answer can be the relief. Of a relief not chosen, nothing is
/// resolved, selected or asked for at all (`crate::survey_terrain`).
///
/// A choice here takes hold on the globe in front of the person: it is
/// composed again around the relief chosen, and the globe on screen keeps
/// drawing until the new one covers it. So the section says nothing about
/// another session — there is nothing to wait for.
///
/// `reliefs` is the session's whole list, and an item's `index` is a place
/// in **that** list: the same place the state counts in (`State::relief`).
/// Which group a relief belongs to is its own
/// ([`crate::embed::SurveyChoice::world`]), so a host that lists them in any
/// order still gets the menu's.
#[cfg_attr(
    not(any(
        all(any(target_os = "macos", target_os = "ios"), feature = "application"),
        target_os = "android",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
fn relief_section(reliefs: &[SurveyChoice]) -> Option<Vec<Entry>> {
    if reliefs.is_empty() {
        return None;
    }
    let entry = |index: usize, relief: &SurveyChoice| match &relief.note {
        None => Entry::Item {
            title: relief.listed_title(),
            ask: Box::new(Ask::Relief {
                index,
                asset: relief.terrain.asset,
            }),
            key: None,
        },
        Some(note) => Entry::Note {
            title: format!("{} — {note}", relief.listed_title()),
        },
    };
    // Each group in the imagery menu's order, over the places the whole
    // list counts in — the host's own order is its own business.
    let group = |world: bool| -> Vec<Entry> {
        let of_group: Vec<(usize, &SurveyChoice)> = reliefs
            .iter()
            .enumerate()
            .filter(|(_, relief)| relief.world == world)
            .collect();
        let only: Vec<SurveyChoice> = of_group.iter().map(|(_, it)| (*it).clone()).collect();
        crate::embed::survey_menu_order(&only)
            .into_iter()
            .map(|at| entry(of_group[at].0, of_group[at].1))
            .collect()
    };
    let mut section = vec![Entry::Item {
        title: "The World's Own Relief".to_owned(),
        ask: Box::new(Ask::HostRelief),
        key: None,
    }];
    for world in [true, false] {
        let group = group(world);
        if !group.is_empty() {
            section.push(Entry::Separator);
            section.extend(group);
        }
    }
    // The ground mesh is not a relief but how finely the relief chosen is
    // turned into triangles, so it sits under the same menu — and it is the
    // one thing here that still waits for the next session.
    section.push(Entry::Separator);
    section.push(Entry::Note {
        title: "Ground mesh — from the next time this viewer opens".to_owned(),
    });
    section.extend(
        crate::ground_mesh::OFFERED
            .iter()
            .map(|(title, simplify)| Entry::Item {
                title: (*title).to_owned(),
                ask: Box::new(Ask::GroundMesh(*simplify)),
                key: None,
            }),
    );
    Some(section)
}

/// The application's own menus, in the order they sit in the bar. The
/// application menu, Window and Help are the platform's and are added where
/// the platform's menu is built.
#[cfg_attr(
    not(any(
        all(any(target_os = "macos", target_os = "ios"), feature = "application"),
        target_os = "android",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
pub(crate) fn layout(
    layers: &[ImageryChoice],
    tilesets: &[TilesetChoice],
    reliefs: &[SurveyChoice],
) -> Vec<(&'static str, Vec<Entry>)> {
    let item = |title: &str, ask: Ask| Entry::Item {
        title: title.to_owned(),
        ask: Box::new(ask),
        key: KEYS.iter().find(|(_, a)| *a == ask).map(|(key, _)| *key),
    };
    let mut view = vec![
        // The ground lit by the sun and seen through the air: off by
        // default, most of the GPU's work at rest (`crate::lighting`).
        item("Lighting", Ask::ToggleLighting),
        // Waves where the terrain's mask says water: off by default.
        item("Procedural Sea", Ask::ToggleSea),
        Entry::Separator,
        item("Wireframe", Ask::ToggleWireframe),
        item("Freeze Selection", Ask::ToggleFreeze),
        Entry::Separator,
    ];
    view.extend(
        DIAGNOSTICS
            .iter()
            .enumerate()
            .map(|(index, name)| item(&format!("Diagnostic View: {name}"), Ask::Diagnostic(index))),
    );
    view.push(item("Next Diagnostic View", Ask::NextDiagnostic));
    view.push(Entry::Separator);
    view.push(item("Save Snapshot", Ask::Do(Command::Snapshot)));
    view.push(item("Record Session", Ask::ToggleRecording));

    let go = vec![
        item("North Up", Ask::Do(Command::NorthUp)),
        item("Centre on Current Location", Ask::Do(Command::Here)),
        Entry::Separator,
        item("Copy Link to This View", Ask::Do(Command::CopyLink)),
        item("Go to Copied Link", Ask::Do(Command::PasteLink)),
    ];

    let mut imagery: Vec<Entry> = crate::embed::menu_order(layers)
        .into_iter()
        .map(|index| (index, &layers[index]))
        .map(|(index, layer)| match &layer.note {
            None => Entry::Item {
                title: layer.listed_title(),
                ask: Box::new(Ask::Imagery(index)),
                key: None,
            },
            Some(note) => Entry::Note {
                title: format!("{} — {note}", layer.listed_title()),
            },
        })
        .collect();
    if layers.len() > 1 {
        imagery.push(Entry::Separator);
        imagery.push(item("Next Layer", Ask::NextImagery));
    }
    // How it is held on the GPU: compressed (the best block format the
    // device holds) or RGBA8, switched under the running session.
    imagery.push(Entry::Separator);
    imagery.push(item("Compress Imagery", Ask::ToggleCompression));
    let time = vec![
        item("A Quarter of an Hour Back", Ask::Shift(-900)),
        item("A Quarter of an Hour On", Ask::Shift(900)),
        item("An Hour Back", Ask::Shift(-3600)),
        item("An Hour On", Ask::Shift(3600)),
        Entry::Separator,
        item("Slower", Ask::Slower),
        item("Faster", Ask::Faster),
        item("Pause", Ask::Pause),
        Entry::Separator,
        item("Now, in Real Time", Ask::Do(Command::ClockNow)),
    ];
    // The budget: its line, and a diagnostic override of the
    // specification the context selects (spec §3.3) — to compare them live.
    let mut budget = vec![
        item("Budget Line", Ask::ToggleBudgetLine),
        item("Budget Window", Ask::ToggleBudgetWindow),
        item(
            "Budget Window: Cumulative",
            Ask::ToggleBudgetWindowCumulative,
        ),
        item("Budget Window: Tables", Ask::ToggleBudgetWindowTables),
        item(
            "Budget Window: Levels With an Issue",
            Ask::ToggleBudgetWindowIssues,
        ),
        item(
            "Budget Window: Preload Reservoir",
            Ask::ToggleBudgetWindowReservoir,
        ),
        item(
            "Budget Window: Sum From Now",
            Ask::Do(Command::BudgetWindow(crate::steer::WindowAsk::Reset)),
        ),
        Entry::Separator,
        item("Specification of the Context", Ask::BudgetSpec(None)),
    ];
    budget.extend(
        [
            ("Interactive", tuile_core::budget::SpecKind::Interactive),
            ("FPV", tuile_core::budget::SpecKind::Fpv),
            ("Known Path", tuile_core::budget::SpecKind::KnownPath),
        ]
        .map(|(name, kind)| {
            item(
                &format!("Diagnostic: Force {name}"),
                Ask::BudgetSpec(Some(kind)),
            )
        }),
    );
    // The lens: the named focal lengths, with a mark beside the one in use,
    // and the two racks. The menu names stops; the wheel under Alt, the URL,
    // the flag and the scripting dictionary take any value between them
    // (`crate::lens` says why the menu cannot hold a slider).
    let mut lens: Vec<Entry> = crate::lens::STOPS
        .iter()
        .map(|mm| item(&format!("{mm:.0} mm"), Ask::Focal(*mm)))
        .collect();
    lens.push(Entry::Separator);
    lens.push(item("Wider", Ask::Wider));
    lens.push(item("Longer", Ask::Longer));
    lens.push(item("Next Mapping", Ask::NextMapping));
    // The mapping (L-8), a choice in the same radio idiom as the layers:
    // the rectilinear lens the globe has always had, then the four a fisheye
    // is made in. A mapping is not a focal length, which is why it cannot be
    // a stop above, and it is not a number to turn up, which is why it is
    // not a rack.
    lens.push(Entry::Separator);
    lens.push(item("Rectilinear", Ask::Mapping(None)));
    lens.extend(crate::lens::Fisheye::ALL.map(|mapping| {
        let mut name = mapping.name().to_owned();
        name[..1].make_ascii_uppercase();
        item(&format!("Fisheye: {name}"), Ask::Mapping(Some(mapping)))
    }));
    // The fisheye's field, which is the value that passes 180°. The stops
    // are names; the wheel under Alt and `G`/`H` rack it continuously, and
    // the link and the dictionary take any value.
    lens.push(Entry::Separator);
    lens.extend(
        crate::lens::FIELD_STOPS
            .iter()
            .map(|deg| item(&format!("Field: {deg:.0}°"), Ask::Field(*deg))),
    );
    lens.push(Entry::Separator);
    lens.push(item(
        "Circle: Inscribed",
        Ask::Circle(crate::lens::ImageCircle::Inscribed),
    ));
    lens.push(item(
        "Circle: Diagonal",
        Ask::Circle(crate::lens::ImageCircle::Diagonal),
    ));
    let mut sections = vec![
        ("View", view),
        ("Go", go),
        ("Lens", lens),
        ("Imagery", imagery),
    ];
    // The relief, beside the imagery: the two menus of what the ground is
    // made of, both a choice of one.
    if let Some(relief) = relief_section(reliefs) {
        sections.push(("Relief", relief));
    }
    sections.extend([("Time", time), ("Budget", budget)]);
    // The host's 3D Tiles, each a switch, when it offers any.
    if !tilesets.is_empty() {
        let items = tilesets
            .iter()
            .enumerate()
            .map(|(index, choice)| Entry::Item {
                title: choice.name.clone(),
                ask: Box::new(Ask::ToggleTileset {
                    index,
                    asset: choice.asset,
                }),
                key: None,
            })
            .collect();
        sections.push(("3D Tiles", items));
    }
    if let Some(section) = telemetry_section(tuile_telemetry::offered()) {
        sections.push(section);
    }
    sections
}

/// The titles of the entries one can choose, by section.
#[cfg(feature = "offscreen")]
pub(crate) fn titles(
    layers: &[ImageryChoice],
    tilesets: &[TilesetChoice],
    reliefs: &[SurveyChoice],
) -> Vec<(&'static str, Vec<String>)> {
    let title = |entry| match entry {
        Entry::Item { title, .. } => Some(title),
        Entry::Separator | Entry::Note { .. } => None,
    };
    layout(layers, tilesets, reliefs)
        .into_iter()
        .map(|(section, entries)| (section, entries.into_iter().filter_map(title).collect()))
        .collect()
}

/// The switches of what is sent to a collector: each only when the
/// configuration names somewhere to send it — a menu offers nothing that
/// would do nothing.
#[cfg_attr(
    not(any(
        all(any(target_os = "macos", target_os = "ios"), feature = "application"),
        target_os = "android",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
fn telemetry_section(offered: tuile_telemetry::Offered) -> Option<(&'static str, Vec<Entry>)> {
    let mut items = Vec::new();
    if offered.metrics {
        items.push(Entry::Item {
            title: "Send Performance Metrics".to_owned(),
            ask: Box::new(Ask::ToggleMetrics),
            key: None,
        });
    }
    if offered.profiling {
        items.push(Entry::Item {
            title: "Send CPU Profiles".to_owned(),
            ask: Box::new(Ask::ToggleProfiling),
            key: None,
        });
    }
    (!items.is_empty()).then_some(("Telemetry", items))
}

pub(crate) use platform::Installed;

#[cfg(all(target_os = "macos", feature = "application"))]
mod platform {
    use std::sync::atomic::{AtomicBool, Ordering};

    use muda::accelerator::Accelerator;
    use muda::{
        AboutMetadata, CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
    };

    use super::{layout, Ask, Entry, State};
    use crate::embed::{ImageryChoice, SurveyChoice, TilesetChoice};
    use crate::steer::{Command, Request};

    /// Set by a click: the platform has just flipped the clicked item's check
    /// mark on its own, whatever the state turns out to be, so the next
    /// [`Installed::show`] must write every mark again.
    static CLICKED: AtomicBool = AtomicBool::new(false);

    /// The menu bar, once it is up. Held because dropping it takes the menus
    /// down, and because the check marks are rewritten as the state changes.
    pub(crate) struct Installed {
        _menu: Menu,
        marks: Vec<(Ask, CheckMenuItem)>,
        shown: Option<State>,
    }

    /// The key equivalent of a bare key. No modifier, on purpose: it is the
    /// key the window answers to, shown where a person looks for it.
    fn bare(key: char) -> Option<Accelerator> {
        key.to_ascii_uppercase().to_string().parse().ok()
    }

    impl Installed {
        /// Builds the menu bar and makes it the application's. Call on the
        /// main thread once the event loop is running. `None`, with a line in
        /// the log, when the platform refuses: a globe without a menu is
        /// still a globe.
        pub(crate) fn install(
            layers: &'static [ImageryChoice],
            tilesets: &[TilesetChoice],
            reliefs: &[SurveyChoice],
        ) -> Option<Self> {
            match Self::build(layers, tilesets, reliefs) {
                Ok(installed) => Some(installed),
                Err(why) => {
                    tracing::error!("no menu bar: {why}");
                    None
                }
            }
        }

        fn build(
            layers: &'static [ImageryChoice],
            tilesets: &[TilesetChoice],
            reliefs: &[SurveyChoice],
        ) -> muda::Result<Self> {
            let identity = crate::embed::identity();
            let menu = Menu::new();

            // The application menu: the platform's own items, in its order.
            let app = Submenu::new(&identity.name, true);
            app.append_items(&[
                &PredefinedMenuItem::about(
                    None,
                    Some(AboutMetadata {
                        name: Some(identity.name.clone()),
                        version: Some(env!("CARGO_PKG_VERSION").to_owned()),
                        copyright: Some("Copyright © lapoule.dev. MIT OR Apache-2.0.".to_owned()),
                        ..AboutMetadata::default()
                    }),
                ),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::services(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::hide(None),
                &PredefinedMenuItem::hide_others(None),
                &PredefinedMenuItem::show_all(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::quit(None),
            ])?;
            menu.append(&app)?;

            // File: the one item that opens something — a configuration
            // file, the way a double-click on one does. ⌘O, the platform's
            // key for it; the window's own O (recording) has no modifier.
            let mut asks = Vec::new();
            let file = Submenu::new("File", true);
            let open = asks.len().to_string();
            asks.push(Ask::Do(Command::OpenConfiguration));
            file.append(&MenuItem::with_id(
                open,
                "Open Configuration…",
                true,
                "CmdOrCtrl+O".parse::<Accelerator>().ok(),
            ))?;
            menu.append(&file)?;

            // The application's own: every item is found again by its place
            // in the layout, which is its id.
            let sections = layout(layers, tilesets, reliefs);
            let mut marks = Vec::new();
            for (title, entries) in &sections {
                let submenu = Submenu::new(title, true);
                for entry in entries {
                    match entry {
                        Entry::Separator => submenu.append(&PredefinedMenuItem::separator())?,
                        Entry::Note { title } => {
                            submenu.append(&MenuItem::new(title, false, None))?;
                        }
                        Entry::Item { title, ask, key } => {
                            let id = asks.len().to_string();
                            asks.push(**ask);
                            let key = key.and_then(bare);
                            if ask.checked(&State::default()).is_some() {
                                let item = CheckMenuItem::with_id(id, title, true, false, key);
                                submenu.append(&item)?;
                                marks.push((**ask, item));
                            } else {
                                submenu.append(&MenuItem::with_id(id, title, true, key))?;
                            }
                        }
                    }
                }
                menu.append(&submenu)?;
            }

            let window = Submenu::new("Window", true);
            window.append_items(&[
                &PredefinedMenuItem::minimize(None),
                &PredefinedMenuItem::maximize(None),
                &PredefinedMenuItem::fullscreen(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::bring_all_to_front(None),
            ])?;
            menu.append(&window)?;

            let help = Submenu::new("Help", true);
            let keys = asks.len().to_string();
            asks.push(Ask::Do(Command::ShowKeys));
            help.append(&MenuItem::with_id(keys, "Keys and Flags", true, None))?;
            menu.append(&help)?;

            menu.init_for_nsapp();
            window.set_as_windows_menu_for_nsapp();
            help.set_as_help_menu_for_nsapp();

            // A click becomes a command on the same queue as the URLs and the
            // scripts, read against the state as last published.
            let count = layers.len();
            MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                CLICKED.store(true, Ordering::Relaxed);
                let Some(ask) = event.id().0.parse::<usize>().ok().and_then(|i| asks.get(i)) else {
                    return;
                };
                let now = crate::snapshot::current()
                    .map(|snapshot| State::of(&snapshot, count))
                    .unwrap_or_default();
                crate::desktop::queue(Request::Do(ask.command(&now)));
            }));

            Ok(Self {
                _menu: menu,
                marks,
                shown: None,
            })
        }

        /// Makes the check marks say `now`. Cheap to call every frame: the
        /// platform is only spoken to when something changed, or when a click
        /// has just moved a mark by itself.
        pub(crate) fn show(&mut self, now: State) {
            let clicked = CLICKED.swap(false, Ordering::Relaxed);
            let now = now.marked();
            if !clicked && self.shown == Some(now) {
                return;
            }
            for (ask, item) in &self.marks {
                if let Some(on) = ask.checked(&now) {
                    item.set_checked(on);
                }
            }
            self.shown = Some(now);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Every key the layout shows is one the platform can show: a key
        /// that does not parse would be an item silently without its key.
        #[test]
        fn every_key_of_the_layout_is_a_key_equivalent() {
            let layers: Vec<ImageryChoice> = (0..9)
                .map(|n| ImageryChoice::new(&format!("l{n}"), &format!("L{n}"), n, ""))
                .collect();
            for (_, entries) in layout(&layers, &[TilesetChoice::new("Mesh", 7)], &[]) {
                for entry in entries {
                    if let Entry::Item {
                        key: Some(key),
                        title,
                        ..
                    } = entry
                    {
                        let parsed = bare(key).unwrap_or_else(|| unreachable!("{title}: {key:?}"));
                        assert!(
                            parsed.modifiers().is_empty(),
                            "{title}: {key:?} gained a modifier"
                        );
                    }
                }
            }
        }
    }
}

/// A page: the menus open from a button over the view; see `crate::web::menu`.
#[cfg(target_arch = "wasm32")]
mod platform {
    pub(crate) use crate::web::menu::Installed;
}

/// A phone: the system's menus, from a button over the view. A terminal:
/// the same, as text.
#[cfg(any(
    all(target_os = "ios", feature = "application"),
    target_os = "android",
    feature = "offscreen",
    test
))]
pub(crate) mod handheld;

#[cfg(all(target_os = "ios", feature = "application"))]
#[path = "menu/ios.rs"]
mod platform;

#[cfg(target_os = "android")]
#[path = "menu/android.rs"]
mod platform;

#[cfg(not(any(
    all(any(target_os = "macos", target_os = "ios"), feature = "application"),
    target_os = "android",
    target_arch = "wasm32"
)))]
mod platform {
    use super::State;
    use crate::embed::{ImageryChoice, SurveyChoice, TilesetChoice};

    /// No menu bar on this platform: the keys are all there is.
    pub(crate) struct Installed;

    impl Installed {
        pub(crate) fn install(
            _layers: &'static [ImageryChoice],
            _tilesets: &[TilesetChoice],
            _reliefs: &[SurveyChoice],
        ) -> Option<Self> {
            None
        }

        pub(crate) fn show(&mut self, _now: State) {}
    }
}

impl Default for State {
    /// Nothing switched on, the first view, the first layer.
    fn default() -> Self {
        Self {
            wireframe: false,
            frozen: false,
            diagnostic: 0,
            layer: 0,
            layers: 1,
            lens: crate::lens::Lens::default(),
            clock: Clock {
                instant: 0.0,
                rate: 1.0,
                resume: 1.0,
                event: None,
            },
            recording: false,
            tilesets: 0,
            metrics: false,
            profiling: false,
            budget_line: false,
            budget_spec: None,
            budget_window: false,
            budget_window_cumulative: false,
            budget_window_tables: false,
            budget_window_issues: false,
            budget_window_reservoir: false,
            compressed: false,
            lit: false,
            sea: crate::sea::Sea::default(),
            relief: 0,
            ground_mesh: tuile_terrain::Simplification::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A command stays small enough to copy, and a menu line with it: the
    /// prediction's numbers asked on the steering route are what grows
    /// with each key (`crate::steer::PredictAsk`).
    #[test]
    fn a_menu_line_stays_small() {
        assert!(
            std::mem::size_of::<Ask>() <= 160,
            "Ask is {} bytes",
            std::mem::size_of::<Ask>()
        );
        assert!(
            std::mem::size_of::<Entry>() <= 48,
            "Entry is {} bytes",
            std::mem::size_of::<Entry>()
        );
    }

    fn three() -> Vec<ImageryChoice> {
        vec![
            ImageryChoice::new("aerial", "Aerial", 2, ""),
            ImageryChoice::new("labels", "Aerial with labels", 3, ""),
            ImageryChoice::new("satellite", "Satellite", 9, ""),
        ]
    }

    /// Two surveys, as a catalogue lists them: one chosen by anybody, one
    /// greyed for want of a credential.
    fn two_surveys() -> Vec<SurveyChoice> {
        vec![
            survey("fr.ign.lidar-hd", "IGN LiDAR HD terrain", -11, None),
            survey(
                "xx.keyed.dtm",
                "Keyed terrain",
                -12,
                Some("needs EXAMPLE_KEY"),
            ),
        ]
    }

    /// The same two with a third whose provider comes first: the menu lists
    /// them by provider, each still switching its own.
    fn three_surveys() -> Vec<SurveyChoice> {
        let mut surveys = two_surveys();
        let mut first = survey("at.bev.dtm", "BEV terrain", -13, None);
        first.provider = Some("Austria".to_owned());
        surveys.push(first);
        surveys
    }

    fn survey(id: &str, name: &str, asset: i64, note: Option<&str>) -> SurveyChoice {
        SurveyChoice {
            id: id.to_owned(),
            name: name.to_owned(),
            terrain: crate::embed::TerrainChoice {
                asset,
                cache: format!("survey-{id}"),
            },
            attribution: "© someone".to_owned(),
            provider: None,
            depicts: Some("LiDAR terrain, 1 m".to_owned()),
            covers: Some("41–51°N 5°W–10°E".to_owned()),
            note: note.map(ToOwned::to_owned),
            world: false,
        }
    }

    /// A world relief, as a host lists it beside the surveys.
    fn world(id: &str, name: &str, asset: i64, note: Option<&str>) -> SurveyChoice {
        SurveyChoice {
            depicts: Some("quantized mesh".to_owned()),
            covers: None,
            world: true,
            ..survey(id, name, asset, note)
        }
    }

    fn items(layers: &[ImageryChoice]) -> Vec<(String, Ask, Option<char>)> {
        layout(
            layers,
            &[
                TilesetChoice::new("Photorealistic 3D Tiles", 2275207),
                TilesetChoice::new("3D Tiles 96188", 96188),
            ],
            &two_surveys(),
        )
        .into_iter()
        .flat_map(|(_, entries)| entries)
        .filter_map(|entry| match entry {
            Entry::Item { title, ask, key } => Some((title, *ask, key)),
            Entry::Separator | Entry::Note { .. } => None,
        })
        .collect()
    }

    /// **Layers are listed by provider, then by what they show, then by
    /// name**, alphabetically in any case, each still asking for its own
    /// layer; a layer that names no provider is ordered by its attribution.
    #[test]
    fn layers_are_listed_by_provider_then_type_then_name() {
        let mut road = ImageryChoice::new("road", "Road", 4, "").by("Microsoft Bing");
        road.depicts = Some("road map".into());
        let mut aerial = ImageryChoice::new("aerial", "Aerial", 2, "").by("Microsoft Bing");
        aerial.depicts = Some("aerial photograph".into());
        let mut labelled =
            ImageryChoice::new("labels", "Aerial with labels", 3, "").by("microsoft bing");
        labelled.depicts = Some("aerial photograph".into());
        let mut plan = ImageryChoice::new("plan", "Plan", 7, "© IGN");
        plan.depicts = Some("road map".into());
        let mut ortho = ImageryChoice::new("ortho", "Ortho", 8, "").by("IGN");
        ortho.depicts = Some("aerial photograph".into());
        let google = ImageryChoice::new("g", "Satellite", 9, "").by("Google");
        let layers = vec![road, aerial, plan, google, labelled, ortho];
        let listed: Vec<(String, Ask)> = items(&layers)
            .into_iter()
            .filter(|(_, ask, _)| matches!(ask, Ask::Imagery(_)))
            .map(|(title, ask, _)| (title, ask))
            .collect();
        assert_eq!(
            listed,
            [
                ("Satellite".to_owned(), Ask::Imagery(3)),
                ("Ortho · aerial photograph".to_owned(), Ask::Imagery(5)),
                ("Plan · road map".to_owned(), Ask::Imagery(2)),
                ("Aerial · aerial photograph".to_owned(), Ask::Imagery(1)),
                (
                    "Aerial with labels · aerial photograph".to_owned(),
                    Ask::Imagery(4)
                ),
                ("Road · road map".to_owned(), Ask::Imagery(0)),
            ]
        );
    }

    /// A layer listed with why it cannot be chosen is a greyed line, with
    /// its reason, and asks for nothing.
    #[test]
    fn a_layer_that_cannot_be_chosen_is_a_greyed_line() {
        let mut layers = three();
        layers[1].note = Some("needs EXAMPLE_KEY".to_owned());
        let imagery = layout(&layers, &[], &[])
            .into_iter()
            .find(|(title, _)| *title == "Imagery")
            .expect("an Imagery menu")
            .1;
        assert!(imagery.contains(&Entry::Note {
            title: "Aerial with labels — needs EXAMPLE_KEY".to_owned()
        }));
        assert!(!items(&layers)
            .iter()
            .any(|(_, ask, _)| *ask == Ask::Imagery(1)));
        assert!(items(&layers)
            .iter()
            .any(|(_, ask, _)| *ask == Ask::Imagery(2)));
    }

    /// The window's keys and the menu's key equivalents are one table: every
    /// key the window answers to is shown on an item that asks for the same
    /// thing, and no item shows a key the window would read otherwise.
    #[test]
    fn every_key_is_a_menu_item_and_every_shown_key_is_that_key() {
        let layers = three();
        let items = items(&layers);
        let mut reached = 0;
        for (c, _) in KEYS {
            let ask = key(c).expect("a key of the table");
            let shown: Vec<_> = items.iter().filter(|(_, _, k)| *k == Some(c)).collect();
            assert_eq!(shown.len(), 1, "the key {c:?} is on {} items", shown.len());
            assert_eq!(
                shown[0].1, ask,
                "the key {c:?} and the item {:?}",
                shown[0].0
            );
            reached += 1;
        }
        assert_eq!(reached, KEYS.len());
        for (title, ask, shown) in &items {
            if let Some(c) = shown {
                assert_eq!(key(*c), Some(*ask), "{title}");
                // Either case, as the window reads it.
                assert_eq!(key(c.to_ascii_uppercase()), Some(*ask));
            }
        }
    }

    /// No two items share a key, and no key means two things.
    #[test]
    fn no_key_is_used_twice() {
        let nine: Vec<ImageryChoice> = (0..12)
            .map(|n| ImageryChoice::new(&format!("l{n}"), &format!("L{n}"), n, ""))
            .collect();
        let mut seen: HashMap<char, String> = HashMap::new();
        for (title, _, key) in items(&nine) {
            if let Some(key) = key {
                if let Some(other) = seen.insert(key, title.clone()) {
                    unreachable!("{key:?} is on both {other:?} and {title:?}");
                }
            }
        }
        // Letters only: a digit is another character on another keyboard.
        assert!(seen.keys().all(char::is_ascii_lowercase), "{seen:?}");
        let mut table: Vec<char> = KEYS.iter().map(|(key, _)| *key).collect();
        table.sort_unstable();
        table.dedup();
        assert_eq!(table.len(), KEYS.len(), "a letter is in the table twice");
        assert!(KEYS.iter().all(|(key, _)| key.is_ascii_lowercase()));
        for not_a_key in ['1', '&', 'x', ' '] {
            assert_eq!(key(not_a_key), None, "{not_a_key:?}");
        }
    }

    /// Every command a person can give by hand is on a menu: the ones the
    /// keys give, each view, each layer.
    #[test]
    fn every_command_is_reachable_from_the_menu() {
        let layers = three();
        let now = State {
            ground_mesh: tuile_terrain::Simplification::default(),
            layers: layers.len(),
            ..State::default()
        };
        let reachable: Vec<Command> = items(&layers)
            .iter()
            .map(|(_, ask, _)| ask.command(&now))
            .collect();
        let mut wanted = vec![
            Command::Wireframe(true),
            Command::Freeze(true),
            Command::NorthUp,
            Command::Here,
            Command::CopyLink,
            Command::PasteLink,
            Command::Snapshot,
        ];
        wanted.extend((0..DIAGNOSTICS.len()).map(Command::Diagnostic));
        wanted.extend((0..layers.len()).map(Command::Imagery));
        // Each tileset, switched from the state it is in.
        wanted.push(Command::Tileset {
            asset: 2275207,
            on: true,
        });
        wanted.push(Command::Tileset {
            asset: 96188,
            on: true,
        });
        // The imagery compressed, from the state it is in: off by default.
        wanted.push(Command::Compression(tuile_wgpu::ImageryCompression::Auto));
        // The ground lit, from the state it is in: off by default.
        wanted.push(Command::Lighting(crate::lighting::Lighting::On));
        // The sea, from the state it is in: off by default.
        wanted.push(Command::Sea(crate::sea::Sea::default().turned(true)));
        // Each survey terrain the host lists, switched from the state it is
        // in: off by default, as a tileset is.
        wanted.push(Command::Surveys(crate::steer::SurveyAsk::One {
            asset: -11,
            on: true,
        }));
        for command in wanted {
            assert!(reachable.contains(&command), "{command:?} is on no menu");
        }
        // And by a key, for everything the key table names.
        for (c, ask) in KEYS {
            assert_eq!(key(c).map(|a| a.command(&now)), Some(ask.command(&now)));
        }
    }

    /// The marks are the state: one view, one layer, and the two switches.
    #[test]
    fn the_check_marks_are_the_state() {
        let layers = three();
        let now = State {
            lens: crate::lens::Lens::default(),
            ground_mesh: tuile_terrain::Simplification::default(),
            wireframe: true,
            frozen: false,
            diagnostic: 2,
            layer: 1,
            layers: layers.len(),
            clock: State::default().clock,
            recording: false,
            tilesets: 0b10,
            metrics: false,
            profiling: false,
            budget_line: false,
            budget_spec: None,
            budget_window: false,
            budget_window_cumulative: false,
            budget_window_tables: false,
            budget_window_issues: false,
            budget_window_reservoir: false,
            compressed: true,
            lit: true,
            sea: crate::sea::Sea::default().turned(true),
            relief: 1,
        };
        let marked: Vec<String> = items(&layers)
            .into_iter()
            .filter(|(_, ask, _)| ask.checked(&now) == Some(true))
            .map(|(title, _, _)| title)
            .collect();
        assert_eq!(
            marked,
            [
                "Lighting",
                "Procedural Sea",
                "Wireframe",
                "Diagnostic View: Coverage",
                // The lens: the stop in use is marked, as the layer in use
                // is. 38 mm is the globe's own field (L-1).
                "38 mm",
                // The mapping and the image circle: the globe's own
                // rectilinear lens is a choice like any other, and it is
                // marked as the one in use (L-8, L-4).
                "Rectilinear",
                "Circle: Inscribed",
                "Aerial with labels",
                "Compress Imagery",
                "IGN LiDAR HD terrain · LiDAR terrain, 1 m · 41–51°N 5°W–10°E",
                // The ground mesh the session is on, one of the six offered
                // and exactly one marked.
                "Tile's own error (exact)",
                "Specification of the Context",
                "3D Tiles 96188"
            ]
        );
        // Actions carry no mark, whatever the state.
        for ask in [
            Ask::Do(Command::NorthUp),
            Ask::NextImagery,
            Ask::NextDiagnostic,
        ] {
            assert_eq!(ask.checked(&now), None);
        }
    }

    /// **The Relief menu is one choice**: the world's own relief first, then
    /// the world reliefs the host lists, then the national LiDAR surveys,
    /// each group in the imagery menu's order; one that cannot be chosen
    /// listed greyed with what it waits for. Exactly one item is marked, and
    /// choosing one never adds it to another. No section at all where the
    /// host offers nothing to choose between.
    #[test]
    fn the_relief_menu_is_one_choice() {
        let layers = three();
        let section = |reliefs: &[SurveyChoice]| {
            layout(&layers, &[], reliefs)
                .into_iter()
                .find(|(title, _)| *title == "Relief")
                .map(|(_, entries)| entries)
        };
        assert!(
            section(&[]).is_none(),
            "no Relief menu where the host offers nothing to choose between"
        );
        let relief = section(&two_surveys()).expect("a Relief menu");
        assert_eq!(
            relief.first(),
            Some(&Entry::Item {
                title: "The World's Own Relief".to_owned(),
                ask: Box::new(Ask::HostRelief),
                key: None,
            }),
            "the world's own relief is the first item, and how one goes back"
        );
        assert!(
            relief.contains(&Entry::Item {
                title: "IGN LiDAR HD terrain · LiDAR terrain, 1 m · 41–51°N 5°W–10°E".to_owned(),
                ask: Box::new(Ask::Relief {
                    index: 0,
                    asset: -11,
                }),
                key: None,
            }),
            "a choice of its own, saying what it is and where it reaches: {relief:?}"
        );
        assert!(
            relief.contains(&Entry::Note {
                title: "Keyed terrain · LiDAR terrain, 1 m · 41–51°N 5°W–10°E \
                        — needs EXAMPLE_KEY"
                    .to_owned()
            }),
            "one that cannot be chosen is greyed, with what it waits for: {relief:?}"
        );
        // Listed by provider, each item still naming its own relief by the
        // place the host gave it.
        let by_provider = section(&three_surveys()).expect("a Relief menu");
        let chosen: Vec<(usize, i64)> = by_provider
            .iter()
            .filter_map(|entry| match entry {
                Entry::Item { ask, .. } => match **ask {
                    Ask::Relief { index, asset } => Some((index, asset)),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            chosen,
            [(2, -13), (0, -11)],
            "the Austrian provider first, each naming the host's own place"
        );
        // **Worlds above surveys**, whatever order the host lists them in.
        let mixed = {
            let mut mixed = vec![world("ion.world-terrain", "World terrain", -21, None)];
            mixed.extend(two_surveys());
            mixed.push(world("ion.arcticdem", "ArcticDEM", -22, None));
            mixed
        };
        let grouped = section(&mixed).expect("a Relief menu");
        let places: Vec<usize> = grouped
            .iter()
            .filter_map(|entry| match entry {
                Entry::Item { ask, .. } => match **ask {
                    Ask::Relief { index, .. } => Some(index),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            places,
            [3, 0, 1],
            "the two worlds (places 0 and 3) before the survey (place 1)"
        );
        // **Nothing about a next session over the relief.** A relief chosen
        // here is laid on the globe in front of the person, which is
        // composed again around it (`crate::survey_terrain`); a menu that
        // tells them to come back later is telling them something untrue.
        // The ground mesh is the one thing here that still waits, and the
        // only note that may say so names it.
        for entry in &relief {
            let said = match entry {
                Entry::Item { title, .. } | Entry::Note { title } => title.as_str(),
                Entry::Separator => continue,
            };
            let waits = said.contains("next time") || said.contains("next session");
            assert!(
                !waits || said.starts_with("Ground mesh"),
                "the Relief menu still puts a relief off to another session: {said:?}"
            );
        }
        // **Exactly one marked, and never two.** Nothing is chosen until the
        // person chooses it, and then the one they chose is the only item
        // marked — the world's own included.
        let off = State {
            layers: layers.len(),
            ..State::default()
        };
        assert_eq!(Ask::HostRelief.checked(&off), Some(true));
        // The first of the two, which is the one that can be chosen: the
        // second waits for a credential and is listed as a note, so no item
        // of it exists to mark.
        let first = State { relief: 1, ..off };
        assert_eq!(Ask::HostRelief.checked(&first), Some(false));
        // The reliefs only: the ground mesh's own rungs share this section
        // and one of them is always marked, which is its own choice.
        let marked = |now: &State| -> usize {
            section(&two_surveys())
                .expect("a Relief menu")
                .iter()
                .filter(|entry| match entry {
                    Entry::Item { ask, .. } => {
                        matches!(**ask, Ask::HostRelief | Ask::Relief { .. })
                            && ask.checked(now) == Some(true)
                    }
                    _ => false,
                })
                .count()
        };
        assert_eq!(marked(&off), 1, "the world's own relief, and nothing else");
        assert_eq!(marked(&first), 1, "one relief chosen, one item marked");
        // And clicking any of them asks for it, never against it: the only
        // way back to the world's own is the menu's first item.
        for (index, asset) in [(0, -11), (1, -12)] {
            let ask = Ask::Relief { index, asset };
            assert_eq!(ask.checked(&off), Some(false));
            assert_eq!(
                ask.command(&off),
                Command::Surveys(crate::steer::SurveyAsk::One { asset, on: true })
            );
            assert_eq!(
                ask.command(&first),
                Command::Surveys(crate::steer::SurveyAsk::One { asset, on: true }),
                "clicking a relief chooses it whatever was chosen before"
            );
        }
        assert_eq!(
            Ask::HostRelief.command(&first),
            Command::Surveys(crate::steer::SurveyAsk::Off)
        );
    }

    /// The clock's keys, read against the published clock: absolute — an
    /// instant and a rate — so one press delivered twice is one change.
    #[test]
    fn the_clock_keys_shift_step_pause_and_resume() {
        let at = |instant, rate, resume| State {
            clock: Clock {
                instant,
                rate,
                resume,
                event: None,
            },
            ..State::default()
        };
        let running = at(1000.0, 60.0, 60.0);
        let clock = |ask: Ask, now: &State| match ask.command(now) {
            Command::Clock { instant, rate } => (instant, rate),
            other => unreachable!("{other:?}"),
        };
        assert_eq!(clock(key('k').unwrap(), &running), (1900.0, 60.0));
        assert_eq!(clock(key('j').unwrap(), &running), (100.0, 60.0));
        assert_eq!(clock(key('u').unwrap(), &running), (4600.0, 60.0));
        assert_eq!(clock(key('y').unwrap(), &running), (-2600.0, 60.0));
        assert_eq!(clock(key('r').unwrap(), &running), (1000.0, 600.0));
        assert_eq!(clock(key('e').unwrap(), &running), (1000.0, 10.0));
        // Slower than real time is backwards: the ladder skips the pause.
        assert_eq!(clock(Ask::Slower, &at(0.0, 1.0, 1.0)), (0.0, -1.0));
        assert_eq!(clock(Ask::Faster, &at(0.0, 3600.0, 3600.0)), (0.0, 3600.0));
        // Paused, then running again at the rate it had.
        assert_eq!(clock(key('p').unwrap(), &running), (1000.0, 0.0));
        assert_eq!(
            clock(key('p').unwrap(), &at(1000.0, 0.0, 60.0)),
            (1000.0, 60.0)
        );
        assert_eq!(Ask::Pause.checked(&at(1000.0, 0.0, 60.0)), Some(true));
        assert_eq!(key('t').unwrap().command(&running), Command::ClockNow);
    }

    /// The menu names the views the renderer draws, in the renderer's order.
    #[test]
    fn the_menu_names_the_views_the_window_cycles() {
        let drawn: Vec<String> = crate::app::DIAGNOSTICS
            .iter()
            .map(|(name, _)| name.to_string())
            .collect();
        let named: Vec<String> = DIAGNOSTICS.iter().map(|n| n.to_lowercase()).collect();
        assert_eq!(named, drawn);
    }

    /// One press delivered twice — to the window and to the menu — is one
    /// change: both are read against the same published state, and what they
    /// become is absolute.
    #[test]
    fn a_press_delivered_twice_asks_for_the_same_thing_twice() {
        let now = State {
            lens: crate::lens::Lens::default(),
            ground_mesh: tuile_terrain::Simplification::default(),
            wireframe: false,
            frozen: true,
            // On the last diagnostic view, so the next is the first again.
            diagnostic: crate::app::DIAGNOSTICS.len() - 1,
            layer: 2,
            layers: 3,
            clock: Clock {
                instant: 1000.0,
                rate: 60.0,
                resume: 60.0,
                event: None,
            },
            recording: false,
            tilesets: 0b1,
            metrics: false,
            profiling: false,
            budget_line: false,
            budget_spec: None,
            budget_window: false,
            budget_window_cumulative: false,
            budget_window_tables: false,
            budget_window_issues: false,
            budget_window_reservoir: false,
            compressed: true,
            lit: true,
            sea: crate::sea::Sea::default().turned(true),
            relief: 1,
        };
        for (ask, command) in [
            (Ask::ToggleWireframe, Command::Wireframe(true)),
            (Ask::ToggleFreeze, Command::Freeze(false)),
            (
                Ask::ToggleTileset { index: 0, asset: 7 },
                Command::Tileset {
                    asset: 7,
                    on: false,
                },
            ),
            (
                Ask::ToggleTileset { index: 1, asset: 8 },
                Command::Tileset { asset: 8, on: true },
            ),
            (Ask::NextDiagnostic, Command::Diagnostic(0)),
            (Ask::NextImagery, Command::Imagery(0)),
            (Ask::Imagery(1), Command::Imagery(1)),
            (
                Ask::ToggleCompression,
                Command::Compression(tuile_wgpu::ImageryCompression::Off),
            ),
            (
                Ask::ToggleLighting,
                Command::Lighting(crate::lighting::Lighting::Off),
            ),
            (Ask::ToggleSea, Command::Sea(crate::sea::Sea::default())),
            (
                Ask::Relief {
                    index: 0,
                    asset: -11,
                },
                Command::Surveys(crate::steer::SurveyAsk::One {
                    asset: -11,
                    on: true,
                }),
            ),
            (
                Ask::HostRelief,
                Command::Surveys(crate::steer::SurveyAsk::Off),
            ),
        ] {
            assert_eq!(ask.command(&now), command);
            assert_eq!(ask.command(&now), ask.command(&now));
        }
    }

    /// The telemetry switches are offered only where something is
    /// configured, and each turns its own switch against the present state.
    #[test]
    fn the_telemetry_menu_follows_what_is_configured() {
        use tuile_telemetry::Offered;
        assert!(telemetry_section(Offered::default()).is_none());
        let asks = |offered| -> Vec<Ask> {
            telemetry_section(offered)
                .map(|(_, entries)| entries)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|e| match e {
                    Entry::Item { ask, .. } => Some(*ask),
                    Entry::Separator | Entry::Note { .. } => None,
                })
                .collect()
        };
        assert_eq!(
            asks(Offered {
                metrics: true,
                profiling: false
            }),
            [Ask::ToggleMetrics]
        );
        assert_eq!(
            asks(Offered {
                metrics: true,
                profiling: true
            }),
            [Ask::ToggleMetrics, Ask::ToggleProfiling]
        );
        let on = State {
            metrics: true,
            ..State::default()
        };
        assert_eq!(Ask::ToggleMetrics.command(&on), Command::Metrics(false));
        assert_eq!(Ask::ToggleProfiling.command(&on), Command::Profiling(true));
        assert_eq!(Ask::ToggleMetrics.checked(&on), Some(true));
    }
}
