// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **What each player does with each construct of the scene language**, and
//! the document that says so (`docs/25-scene-support.md`).
//!
//! The constructs are read from the language's JSON Schema, so that a new one
//! cannot be forgotten. Each has one probe or more ([`probes`]): two scenes
//! that differ by that construct alone. Each player is given both, through the
//! code it opens a scene with, and what it would hand its engine is compared:
//!
//! - **drawn**: the two reach the engine differently, or one is refused and
//!   the other is not;
//! - **refused**: the player rejects the scene, at a node;
//! - **ignored**: the player accepts both and hands its engine the same thing.
//!   What was written did not happen, and nothing said so.
//!
//! "Drawn" is what reaches the engine, not a pixel read back.

mod probes;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use serde_json::Value;
use tuile_overlay::name::Letters;
use tuile_scene::{
    Document, PoseSignal, PoseSignalFactory, SignalFrame, SignalInit, SignalPose, Signals,
};

use crate::embed::ImageryChoice;
use crate::scene::Played;

const SCHEMA: &str = include_str!("../../../../tuile-scene/schema/scene.schema.json");
const COMMITTED: &str = include_str!("../../../../../docs/25-scene-support.md");

/// The one module a probe names that the players are offered.
pub(super) const DIGEST: &str =
    "sha256:7777777777777777777777777777777777777777777777777777777777777777";

/// The shown seconds a played scene is read at.
const SHOWN: [f64; 12] = [
    0.0, 0.5, 1.0, 2.0, 3.0, 5.0, 6.0, 7.5, 9.0, 9.75, 10.0, 12.0,
];
/// The frames a film is read at.
const FRAMES: [u32; 11] = [1, 16, 31, 61, 91, 151, 181, 226, 271, 293, 300];
const SIZE_PX: [f64; 2] = [1280.0, 720.0];

// ── The constructs ──────────────────────────────────────────────────────

/// Every construct of the language: each key of each definition of the
/// schema (`Layer.opacity`), and each word of each closed list
/// (`TilesetGround=kept`).
fn constructs() -> BTreeSet<String> {
    let schema: Value = serde_json::from_str(SCHEMA).expect("the schema");
    let definitions = &schema["definitions"];
    let mut found = BTreeSet::new();
    let mut seen = BTreeSet::new();
    walk(&schema, "Document", definitions, &mut seen, &mut found);
    found
}

fn walk(
    node: &Value,
    owner: &str,
    definitions: &Value,
    seen: &mut BTreeSet<String>,
    found: &mut BTreeSet<String>,
) {
    let Value::Object(entries) = node else {
        return;
    };
    if let Some(reference) = entries.get("$ref").and_then(Value::as_str) {
        let name = reference.rsplit('/').next().expect("a name");
        if seen.insert(name.to_owned()) {
            walk(&definitions[name], name, definitions, seen, found);
        }
    }
    if let Some(properties) = entries.get("properties").and_then(Value::as_object) {
        for (key, item) in properties {
            let path = format!("{owner}.{key}");
            found.insert(path.clone());
            walk(item, &path, definitions, seen, found);
        }
    }
    let word = |value: &Value| value.as_str().map(|word| format!("{owner}={word}"));
    found.extend(entries.get("const").and_then(word));
    let words = entries.get("enum").and_then(Value::as_array);
    found.extend(words.into_iter().flatten().filter_map(word));
    for key in ["anyOf", "oneOf", "allOf", "items", "additionalProperties"] {
        match entries.get(key) {
            Some(Value::Array(items)) => {
                for item in items {
                    walk(item, owner, definitions, seen, found);
                }
            }
            Some(item) => walk(item, owner, definitions, seen, found),
            None => {}
        }
    }
}

// ── The players ─────────────────────────────────────────────────────────

/// What a player makes of a scene: what it hands its engine, or the node it
/// refuses.
type Outcome = Result<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Player {
    Viewer,
    Terminal,
    Page,
    FilmCommand,
    FilmPage,
}

const PLAYERS: [(Player, &str); 5] = [
    (Player::Viewer, "Viewer"),
    (Player::Terminal, "Terminal"),
    (Player::Page, "Web page"),
    (Player::FilmCommand, "Film (command)"),
    (Player::FilmPage, "Film (page)"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Drawn,
    Refused,
    Ignored,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cell {
    state: State,
    /// The node refused, when the refusal names one.
    at: String,
}

impl Cell {
    fn of(without: &Outcome, with: &Outcome) -> Self {
        let (state, at) = match (without, with) {
            (_, Err(at)) => (State::Refused, at.clone()),
            (Ok(a), Ok(b)) if a == b => (State::Ignored, String::new()),
            _ => (State::Drawn, String::new()),
        };
        Self { state, at }
    }

    fn written(&self) -> String {
        match self.state {
            State::Drawn => "drawn".to_owned(),
            State::Ignored => "**ignored**".to_owned(),
            State::Refused if self.at.is_empty() => "refused".to_owned(),
            State::Refused => format!("refused `{}`", self.at),
        }
    }
}

/// The node a sentence of refusal names: the first word of it that is a JSON
/// Pointer.
fn node(sentence: &str) -> String {
    const ROOTS: [&str; 10] = [
        "atmosphere",
        "camera",
        "define",
        "ground",
        "layers",
        "look",
        "picture",
        "scene",
        "sky",
        "time",
    ];
    sentence
        .split_whitespace()
        .map(|word| word.trim_end_matches([':', ',', '.']))
        .find(|word| {
            word.strip_prefix('/').is_some_and(|rest| {
                ROOTS.contains(&rest.split('/').next().unwrap_or_default())
                    && rest
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-/.".contains(c))
            })
        })
        .unwrap_or_default()
        .to_owned()
}

/// A camera module that looks at the Earth's centre from somewhere that
/// depends on **everything it was given**, so that an argument or an input
/// that reaches it moves its eye.
struct Rig;

struct Given(f64);

impl PoseSignal for Given {
    fn at(&self, shown_s: f64) -> Result<SignalFrame, String> {
        Ok(SignalFrame {
            pose: SignalPose {
                eye_ecef: [7e6 + shown_s + self.0, 0.0, 0.0],
                forward: [-1.0, 0.0, 0.0],
                up: [0.0, 0.0, 1.0],
                fovy_deg: 40.0,
            },
            places: Default::default(),
            at_unix: Some(1_782_021_600.0 + 10.0 * shown_s),
        })
    }
}

impl PoseSignalFactory for Rig {
    fn init(&self, init: &SignalInit) -> Result<Box<dyn PoseSignal>, String> {
        let text = format!("{:?}{:?}", init.params, init.inputs);
        let sum: u32 = text
            .bytes()
            .fold(0, |sum, b| sum.wrapping_mul(31).wrapping_add(u32::from(b)));
        Ok(Box::new(Given(f64::from(sum % 100_000))))
    }
}

fn signals() -> Signals {
    Signals::default().with(DIGEST, Arc::new(Rig))
}

/// The imagery the host lists, by the keys a probe names.
fn host_layers() -> Vec<ImageryChoice> {
    ["example.aerial", "example.bare", "example.roads"]
        .into_iter()
        .zip(2..)
        .map(|(key, asset)| ImageryChoice::new(key, key, asset, "© host"))
        .collect()
}

/// A machine with no settings of its own: nothing kept, nothing set.
struct Bare;

impl crate::host::Host for Bare {
    fn var(&self, _: &str) -> Option<String> {
        None
    }
    fn read(&self, path: &std::path::Path) -> std::io::Result<String> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            path.display().to_string(),
        ))
    }
    fn is_macos(&self) -> bool {
        false
    }
}

fn typeset(words: &str, em: f32) -> Letters {
    let mask = tuile_ui::Font::bundled().rasterize(words, em);
    Letters {
        width: mask.width,
        height: mask.height,
        coverage: mask.coverage,
    }
}

/// What a window or a page reads of a scene as it plays it
/// (`app::scene_play`): the eye, the instant and the marks at each second.
fn played(played: Option<&Played>) -> String {
    let Some(played) = played else {
        return "not played".to_owned();
    };
    let mut out = format!(
        "{:?} {} {}",
        played.length_s, played.drives_the_eye, played.sets_the_instant
    );
    for shown_s in SHOWN {
        let camera = played
            .scene
            .view_at(shown_s)
            .ok()
            .flatten()
            .map(|view| view.camera());
        let clocks = played.scene.clocks(shown_s);
        let instant = played
            .sets_the_instant
            .then_some((clocks.at_unix, clocks.scene_s));
        let _ = write!(out, "|{camera:?} {instant:?}");
        if let Some(camera) = &camera {
            let picture = tuile_scene::picture(camera, SIZE_PX);
            let marks = played.scene.marks(shown_s, &picture, &typeset);
            let _ = write!(out, " {:?} {:?}", marks.routes, marks.names);
        }
    }
    out
}

/// A desktop's window and a terminal: `--scene`, opened and applied
/// (`native::scene`), then the settings both resolve (`settings::scene`).
/// A terminal offers no tileset of the host's own.
fn desktop(document: &Document, terminal: bool) -> Outcome {
    let opened = crate::scene::opened_with(document, &signals()).map_err(|r| r.path)?;
    let arguments = vec!["--scene".to_owned(), "scene.json".to_owned()];
    let mut invocation = crate::start::parse(&arguments).expect("a command line");
    let mut settings = crate::config_file::Settings::default();
    let taken = super::scene::apply(
        opened,
        &arguments,
        "ion",
        &host_layers(),
        &mut invocation,
        &mut settings,
    )
    .map_err(|r| r.path)?;
    let crate::start::Invocation::Run {
        clock, lighting, ..
    } = &invocation
    else {
        panic!("a run");
    };
    let scene = super::settings::scene(
        super::settings::SceneFlags {
            compression: None,
            encode_level: None,
            lighting: *lighting,
            sea: None,
            lens: None,
            clock: *clock,
            scene: taken.opened.clone(),
        },
        &Bare,
        &super::settings::Kept::default(),
        &|_| None,
    )
    .expect("settings");
    let offered = (!terminal).then_some(&taken.offered);
    Ok(format!(
        "{invocation:?} {settings:?} {offered:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {}",
        taken.offered,
        taken.on,
        taken.fit,
        scene.lighting,
        scene.clock,
        scene.air,
        scene.compensation_ev,
        played(scene.played.as_ref()),
    ))
}

/// A page: `createViewer({ scene })` (`web::options`).
fn page(document: &Document) -> Outcome {
    crate::web::options::keep_prepared(signals());
    let options: crate::web::options::Options =
        serde_json::from_value(serde_json::json!({
            "profile": "desktop",
            "sources": { "catalog": { "url": "https://c.example/" }, "terrain": { "asset": 1 }, "imagery": [] },
            "scene": document.to_canonical_json(),
        }))
        .expect("options");
    let scene = options.scene();
    crate::web::options::keep_prepared(Signals::default());
    let scene = scene
        .map_err(|sentence: String| node(&sentence))?
        .expect("a scene");
    Ok(format!(
        "{:?} {:?} {:?} {:?} {} {}",
        scene.view,
        scene.clock,
        scene.air,
        scene.compensation_ev,
        scene.lit,
        played(scene.played.as_ref()),
    ))
}

fn hosted() -> tuile_film::Hosted {
    tuile_film::Hosted {
        signals: signals(),
        ..Default::default()
    }
}

/// Ground under a camera held over it, made up: high, and never level, so
/// that a clearance raises the eye and a smoothing changes the raise.
fn heights(film: &tuile_film::SceneFilm) -> (String, Option<Vec<Option<f64>>>) {
    match film.ground_wanted() {
        None => (String::new(), None),
        Some(wanted) => {
            let heights = (0..wanted.places.len())
                .map(|i| Some(5000.0 + 100.0 * ((i * 7) % 13) as f64))
                .collect();
            (format!("{wanted:?}"), Some(heights))
        }
    }
}

/// Every frame's marks and light, as a render asks for them.
fn frames(
    film: &tuile_film::SceneFilm,
    look: tuile_film::Look,
    views: &[tuile_film::BakedView],
) -> String {
    use tuile_film::Overlays as _;
    let mut overlays = film.overlays(look);
    let mut out = format!("{} frames {views:?}", film.frames());
    for frame in FRAMES {
        let Some(view) = views.get(frame as usize - 1) else {
            continue;
        };
        // A frame the scene does not light is lit by its instant, where it
        // has one (`Order::clock`).
        let light = overlays.light(frame).or_else(|| {
            film.instant(frame)
                .map(|t| tuile_film::FrameLight::at_instant(t, &look))
        });
        let marks = film.marks(frame, view);
        let _ = write!(out, "|{light:?} {:?} {:?}", marks.routes, marks.names);
    }
    out
}

/// A film made by the command (`tuile-film-produce`): the file read, the
/// bake set out on it, the rendering asked for.
fn film_command(document: &Document) -> Outcome {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("scene.json");
    std::fs::write(&path, document.to_canonical_json()).expect("written");
    let (film, made) = tuile_film_native::scene::read_made(&path, None, &hosted())
        .map_err(|e| node(&e.to_string()))?;
    let mut bake = bake();
    let (wanted, ground) = heights(&film);
    let film = match ground {
        // A clearance is read from the relief's own source: given here.
        Some(ground) => film
            .over_ground(&ground)
            .map_err(|e| node(&e.to_string()))?,
        None => futures_executor::block_on(tuile_film_native::scene::set_out(
            film,
            &mut bake,
            Some(&probes::catalogue()),
        ))
        .map_err(|e| node(&e.to_string()))?,
    };
    let rendering = tuile_film_native::engine::RenderSpec::default()
        .rendering_of(&film)
        .map_err(|e| node(&e.to_string()))?;
    let views = film.views(SIZE_PX).map_err(|e| node(&e.to_string()))?;
    Ok(format!(
        "{made:?} {:?} {:?} {:?} {:?} {wanted} {:?} {:?} {:?} {}",
        bake.terrain,
        bake.imagery,
        bake.addressed,
        bake.surveys,
        rendering.order,
        rendering.sun,
        (rendering.codec, rendering.bitrate),
        frames(&film, rendering.order.look, &views),
    ))
}

fn bake() -> tuile_bake::tape::TapeBake {
    tuile_bake::tape::TapeBake {
        token: String::new(),
        cache_dir: None,
        poses: Vec::new(),
        viewport: (SIZE_PX[0], SIZE_PX[1]),
        sse: None,
        terrain: None,
        imagery: None,
        content: tuile_pack::Content::References,
        ground: tuile_bake::open::Ground::Ion,
        night_lights: None,
        night: tuile_bake::open::NightSpec::default(),
        substitute: None,
        sources: None,
        catalogue: None,
        surveys: Vec::new(),
        addressed: Default::default(),
        detail: Vec::new(),
    }
}

/// A film made in a page (`tuile_film_web::film`), which is built for a
/// browser alone: the calls it makes on a scene's film, made here, and
/// [`the_film_of_a_page_reads_no_more_of_a_scene_than_this`] holds the list.
/// Its size, its cadence, its sources and its tileset are the page's.
fn film_page(document: &Document) -> Outcome {
    let film =
        tuile_film::SceneFilm::of_hosted(document, 30.0, &hosted()).map_err(|e| e.path.clone())?;
    film.made_in_a_page().map_err(|e| e.path.clone())?;
    let (wanted, ground) = heights(&film);
    let film = match ground {
        Some(ground) => film
            .over_ground(&ground)
            .map_err(|e| node(&e.to_string()))?,
        None => film,
    };
    let views = film.views(SIZE_PX).map_err(|e| node(&e.to_string()))?;
    let mut air = tuile_atmosphere::AirTuning::default();
    film.tune(&mut air);
    let mut look = tuile_film::Look::default().tuned(&air);
    if film.lit() {
        if film.instant(1).is_none() {
            return Err(String::new());
        }
        look.atmosphere = Some(air.params);
    }
    // What `look_of` hands the renderer is the look alone.
    Ok(format!(
        "{wanted} {look:?} {:?} {}",
        film.instant(1),
        frames(&film, look, &views),
    ))
}

fn outcome(player: Player, document: &Result<Document, String>) -> Outcome {
    // What the language itself refuses, every player refuses.
    let document = document.as_ref().map_err(Clone::clone)?;
    match player {
        Player::Viewer => desktop(document, false),
        Player::Terminal => desktop(document, true),
        Player::Page => page(document),
        Player::FilmCommand => film_command(document),
        Player::FilmPage => film_page(document),
    }
}

/// The documentation site's first scene is one every player takes whole: the
/// site says so, and this is what holds it to that.
#[test]
fn every_player_takes_the_documentations_first_scene() {
    let document = tuile_scene::from_yaml(include_str!(
        "../../../../tuile-scene/tests/examples/walk.yaml"
    ))
    .map_err(|e| e.to_string());
    let refused: Vec<_> = PLAYERS
        .iter()
        .filter_map(|&(player, name)| Some((name, outcome(player, &document).err()?)))
        .collect();
    assert!(refused.is_empty(), "{refused:#?}");
}

// ── The matrix ──────────────────────────────────────────────────────────

struct Row {
    of: &'static str,
    context: &'static str,
    cells: [Cell; 5],
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    // Every probe that is not what it says it is, at once.
    let mut wrong = Vec::new();
    for probe in probes::probes() {
        let [without, with] = [&probe.without, &probe.with].map(|fragment| probes::read(fragment));
        let (of, context) = (probe.of, probe.context);
        match (&without, &with) {
            (Err(at), _) if !probe.refused_by_the_language => {
                wrong.push(format!("{of} ({context}): not read without it, at {at}"));
            }
            (_, Err(at)) if !probe.refused_by_the_language => {
                wrong.push(format!("{of} ({context}): not read with it, at {at}"));
            }
            (_, Ok(_)) if probe.refused_by_the_language => {
                wrong.push(format!("{of} ({context}): read by the language"));
            }
            _ => {}
        }
        let cells = PLAYERS
            .map(|(player, _)| Cell::of(&outcome(player, &without), &outcome(player, &with)));
        rows.push(Row { of, context, cells });
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    rows
}

fn document() -> String {
    let mut rows = rows();
    rows.sort_by_key(|row| row.of);
    let mut out = String::from(HEADER);
    let _ = writeln!(out, "## Silently ignored\n");
    let _ = writeln!(
        out,
        "Every cell here is a defect: the scene is accepted and what it says does not happen.\n"
    );
    let _ = writeln!(out, "| Construct | Context | Ignored by |\n|---|---|---|");
    for row in &rows {
        let by: Vec<&str> = PLAYERS
            .iter()
            .zip(&row.cells)
            .filter(|(_, cell)| cell.state == State::Ignored)
            .map(|((_, name), _)| *name)
            .collect();
        if !by.is_empty() {
            let _ = writeln!(
                out,
                "| `{}` | {} | {} |",
                row.of,
                row.context,
                by.join(", ")
            );
        }
    }
    let _ = writeln!(out, "\n## The matrix\n");
    let names = PLAYERS.map(|(_, name)| name);
    let _ = writeln!(out, "| Construct | Context | {} |", names.join(" | "));
    let _ = writeln!(out, "|---|---|{}", "---|".repeat(PLAYERS.len()));
    for row in &rows {
        let cells = row.cells.each_ref().map(Cell::written);
        let _ = writeln!(
            out,
            "| `{}` | {} | {} |",
            row.of,
            row.context,
            cells.join(" | ")
        );
    }
    let _ = writeln!(out, "\n## Constructs with nothing to draw\n");
    let _ = writeln!(out, "| Construct | Why |\n|---|---|");
    for (of, why) in probes::NOTHING_TO_DRAW {
        let _ = writeln!(out, "| `{of}` | {why} |");
    }
    out
}

const HEADER: &str = "\
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# What each player draws of a scene

Generated by a test (`crates/tuile-viewer/src/native/conformance`), which
fails when this file and the players disagree. Do not edit it: run
`TUILE_SCENE_WRITE_SUPPORT=1 cargo test -p tuile-viewer --lib conformance`.

The constructs are those of the scene language's JSON Schema
(`crates/tuile-scene/schema/scene.schema.json`, which describes each). Each is
tried by two scenes that differ by it alone, given to each player through the
code it opens a scene with.

- **drawn**: what the construct says reaches the player's engine. This is not
  a pixel read back. Where the other value of a probe is one the player
  refuses (a default spelled out, against what it cannot do), it means no more
  than that the player takes this one.
- **refused**: the player rejects the scene, at the node shown. A construct the
  language itself does not read yet is refused by every player.
- **ignored**: the player accepts the scene and does nothing with the construct.

The players:

- **Viewer**: the desktop and phone window, `--scene`.
- **Terminal**: the same viewer drawn into a terminal.
- **Web page**: `createViewer({ scene })`.
- **Film (command)**: `tuile-film-produce`.
- **Film (page)**: a film made in a browser (`tuile-film-web`).

In a film made in a page the relief, the imagery and the picture are the
page's to resolve from the scene and give: that film reads none of them and
does not check that the page did, which is why they stand as **ignored** in its
column.

The players are the stock ones: none is built with a host's extension, and the
one camera module they are offered is the test's. The host's asset service is
the one a film knows.

";

/// **Every construct of the language is probed**, or said to draw nothing,
/// with the reason.
#[test]
fn every_construct_of_the_language_is_probed() {
    let constructs = constructs();
    let mut probed: BTreeSet<&str> = probes::probes().iter().map(|p| p.of).collect();
    for (of, why) in probes::NOTHING_TO_DRAW {
        assert!(!why.is_empty(), "{of}");
        assert!(probed.insert(of), "{of}: probed, and said to draw nothing");
    }
    let missing: Vec<&String> = constructs
        .iter()
        .filter(|c| !probed.contains(c.as_str()))
        .collect();
    assert!(missing.is_empty(), "no probe for {missing:?}");
    let unknown: Vec<&&str> = probed
        .iter()
        .filter(|p| !constructs.contains(**p))
        .collect();
    assert!(unknown.is_empty(), "not of the schema: {unknown:?}");
    let mut rows = BTreeMap::new();
    for probe in probes::probes() {
        *rows.entry((probe.of, probe.context)).or_insert(0) += 1;
    }
    assert!(rows.values().all(|n| *n == 1), "a row written twice");
}

/// **The document says what the players do.**
#[test]
fn the_support_document_is_what_the_players_do() {
    let written = document();
    if std::env::var_os("TUILE_SCENE_WRITE_SUPPORT").is_some() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/25-scene-support.md"
        );
        std::fs::write(path, &written).expect("written");
        return;
    }
    if written != COMMITTED {
        println!("----- BEGIN SUPPORT -----\n{written}----- END SUPPORT -----");
        let differs: Vec<(&str, &str)> = written
            .lines()
            .filter(|line| !COMMITTED.contains(line))
            .take(20)
            .map(|line| ("now", line))
            .collect();
        panic!(
            "docs/25-scene-support.md is not what the players do: {differs:#?}\n\
             TUILE_SCENE_WRITE_SUPPORT=1 cargo test -p tuile-viewer --lib conformance"
        );
    }
}

/// What a player still accepts and does nothing with, and why it is not
/// refused. Anything else ignored is a defect.
const STILL_SILENT: [(Player, &[&str], &str); 2] = [
    (
        Player::FilmPage,
        &[
            "AssetService.asset",
            "AssetService.service",
            "Document.ground",
            "Document.layers",
            "Document.picture",
            "Encode.codec",
            "Encode.mbps",
            "Ground.from",
            "Ground.surveyed",
            "Layer.from",
            "Layer.kind",
            "Layer.pictures",
            "Layer.visible",
            "LayerKind=imagery",
            "Picture.encode",
            "Picture.error_px",
            "Picture.fps",
            "Picture.height_px",
            "Picture.samples",
            "Picture.width_px",
            "Pictures=photograph",
            "Pictures=reflectance",
            "Provider.asset-service",
            "Provider.catalogue",
            "Provider.tiles",
            "Provider.url",
            "Scheme=geographic",
            "Scheme=webmercator",
            "Surveyed.from",
            "Tiles.levels",
            "Tiles.scheme",
            "Tiles.template",
        ],
        "the relief, the imagery and the picture are the page's to resolve \
         and give (`Ground`, `Job`): refusing them would refuse every scene \
         whose page does",
    ),
    (
        Player::FilmCommand,
        &[
            "Layer.pictures",
            "Pictures=photograph",
            "Pictures=reflectance",
        ],
        "a film lights every imagery as a reflectance, and `photograph` is \
         the language's default: to be decided in the language",
    ),
];

/// **Nothing is accepted and ignored**, but what is listed with its reason.
#[test]
fn nothing_is_accepted_and_ignored_but_what_is_listed() {
    let mut silent = BTreeSet::new();
    for row in rows() {
        for ((_, name), cell) in PLAYERS.iter().zip(&row.cells) {
            if cell.state == State::Ignored {
                silent.insert((*name, row.of));
            }
        }
    }
    let mut listed = BTreeSet::new();
    for (player, constructs, why) in STILL_SILENT {
        assert!(!why.is_empty());
        let (_, name) = PLAYERS
            .iter()
            .find(|(p, _)| *p == player)
            .expect("a player");
        listed.extend(constructs.iter().map(|of| (*name, *of)));
    }
    let unlisted: Vec<_> = silent.difference(&listed).collect();
    assert!(unlisted.is_empty(), "accepted and ignored: {unlisted:#?}");
    let stale: Vec<_> = listed.difference(&silent).collect();
    assert!(stale.is_empty(), "no longer ignored: {stale:#?}");
}

/// The page's film is built for a browser alone: [`film_page`] makes its calls
/// on a scene's film by hand. It starts reading more of a scene the day one of
/// these is written in it, and that column is then wrong.
#[test]
fn the_film_of_a_page_reads_no_more_of_a_scene_than_this() {
    let film = include_str!("../../../../tuile-film-web/src/film.rs");
    let work = include_str!("../../../../tuile-film-web/src/work.rs");
    for source in [film, work] {
        // `self.ground.sources` is the page's own, not the scene's.
        for unread in [".sources()", ".sun()", "host::picture"] {
            assert!(!source.contains(unread), "{unread}");
        }
    }
    for read in [
        "film.made_in_a_page()",
        "film.tune(",
        "film.lit()",
        "ground_wanted()",
    ] {
        assert!(film.contains(read), "{read}");
    }
    // The command film's `picture` is taken by the command itself.
    let command = include_str!("../../../../tuile-film-native/src/produce_command.rs");
    for field in [
        "width_px",
        "height_px",
        "fps",
        "samples",
        "error_px",
        "codec",
        "mbps",
    ] {
        assert!(command.contains(&format!("stated.{field}")), "{field}");
    }
    // The terminal opens a scene as the window does.
    let offscreen = include_str!("../../offscreen.rs");
    for read in ["native::taken_from_the_scene", "native::settings::scene("] {
        assert!(offscreen.contains(read), "{read}");
    }
}
