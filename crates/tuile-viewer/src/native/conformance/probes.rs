// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The probes of the matrix: for each construct of the language, two scenes
//! that differ by it alone.
//!
//! Each is written as the top-level keys it puts over one base scene — a date,
//! and a camera of one span of ten seconds, which every player takes. Where a
//! player takes a construct in one setting and not in another (a still
//! camera, a second layer), the setting is a probe of its own, named by its
//! context.

use serde_json::Value;
use tuile_catalogue::Catalogue;
use tuile_scene::Document;

use super::DIGEST;

/// What says nothing a picture could show.
pub(super) const NOTHING_TO_DRAW: &[(&str, &str)] = &[
    ("Document.scene", "the language's version"),
    (
        "Document.authoring",
        "the authoring tool's own value, read by nothing",
    ),
    (
        "Layer.name",
        "what the layer is called, to tell it from the others",
    ),
    (
        "Module.from",
        "where a module's bytes are fetched: the digest says which they are",
    ),
    (
        "ModuleSource.url",
        "where a module's bytes are fetched: the digest says which they are",
    ),
    (
        "Module.implements",
        "which interface a module is: each is probed by name",
    ),
    (
        "Module.params",
        "declares what `with` may give, which is probed by what is given",
    ),
    (
        "ParamType=point",
        "no argument of this type may be given in this version",
    ),
    (
        "ParamType=pose",
        "no argument of this type may be given in this version",
    ),
    (
        "Interface=scalar-signal",
        "no place of this version takes such a module",
    ),
    (
        "Interface=constraint",
        "no place of this version takes such a module",
    ),
    (
        "Interface=layer",
        "no place of this version takes such a module",
    ),
    (
        "Interface=surface",
        "no place of this version takes such a module",
    ),
    (
        "Interface=format",
        "no place of this version takes such a module",
    ),
    (
        "Interface=provider",
        "no place of this version takes such a module",
    ),
    (
        "Interface=scale",
        "no place of this version takes such a module",
    ),
];

pub(super) struct Probe {
    pub(super) of: &'static str,
    pub(super) context: &'static str,
    pub(super) without: String,
    pub(super) with: String,
    /// The language reads the construct no further than to refuse it.
    pub(super) refused_by_the_language: bool,
}

const BASE: &str = r#"
scene: 0
time: { at: "2026-06-21T12:00:00Z" }
camera: { then: [ { pose: { eye: { lon: 6.8, lat: 45.8, height_m: 4000 }, heading_deg: 20, pitch_deg: 20 }, until: 10 } ] }
"#;

/// The scene of `fragment` over the base, or the node the language refuses.
pub(super) fn read(fragment: &str) -> Result<Document, String> {
    let tree = |text: &str| -> Value {
        tuile_scene::read::read_yaml(text).unwrap_or_else(|e| panic!("{e}: {text}"))
    };
    let mut scene = tree(BASE);
    if !fragment.is_empty() {
        let over = tree(fragment);
        for (key, value) in over.as_object().expect("a map") {
            scene[key] = value.clone();
        }
    }
    tuile_scene::from_json(&scene.to_string()).map_err(|e| e.path.pointer())
}

/// The catalogue the probes' entries are of.
pub(super) fn catalogue() -> Catalogue {
    let mut text = String::from("schema_version = 1\n");
    for name in ["aerial", "bare", "roads"] {
        text.push_str(&format!(
            "\n[[source]]\nid = \"example.{name}\"\nname = \"{name}\"\nkind = \"imagery\"\n\
             reader = \"tile-template\"\ntemplate = \"https://a.example.org/{name}/{{z}}/{{x}}/{{y}}.jpg\"\n\
             crs = 3857\nlicence = \"CC-BY-4.0\"\nattribution = \"(c) {name}\"\n"
        ));
    }
    for name in ["relief", "relief2"] {
        text.push_str(&format!(
            "\n[[source]]\nid = \"example.{name}\"\nname = \"{name}\"\nkind = \"terrain\"\n\
             reader = \"quantized-mesh\"\nurl = \"https://t.example.org/{name}/layer.json\"\n\
             vertical_datum = \"ellipsoid\"\nlicence = \"CC-BY-4.0\"\nattribution = \"(c) {name}\"\n"
        ));
    }
    for name in ["survey", "survey2"] {
        text.push_str(&format!(
            "\n[[source]]\nid = \"example.{name}\"\nname = \"{name}\"\nkind = \"terrain\"\n\
             reader = \"file-grid\"\ntemplate = \"https://s.example.org/{name}/{{e}}_{{n}}.tif\"\n\
             crs = 2154\nsquare_size = 1000.0\nelevation_encoding = \"geotiff\"\n\
             vertical_datum = \"ellipsoid\"\nbbox = [2.0, 42.4, 3.2, 42.9]\nzoom = [12, 18]\n\
             licence = \"etalab-2.0\"\nattribution = \"(c) {name}\"\n"
        ));
    }
    let loaded = Catalogue::read(text.as_bytes()).expect("a catalogue");
    assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
    loaded.catalogue
}

// ── Pieces of a scene ───────────────────────────────────────────────────

const EYE: &str = "{ lon: 6.8, lat: 45.8, height_m: 4000 }";
const WALK: &str = "walk: { timed: { of: { line: [[6.80, 45.80, 1000], [6.86, 45.82, 2000], [6.81, 45.86, 3000]] }, stops: [[0, 0], [1, 10]] } }";
const PEAK: &str = "peak: { lon: 6.81, lat: 45.83, height_m: 2500, name: \"Peak\" }";

fn pose(eye: &str, heading: &str, pitch: &str) -> String {
    format!("{{ eye: {eye}, heading_deg: {heading}, pitch_deg: {pitch} }}")
}

/// A camera of one span of ten seconds, at this pose.
fn moving(eye: &str, heading: &str, pitch: &str) -> String {
    format!(
        "camera: {{ then: [ {{ pose: {}, until: 10 }} ] }}",
        pose(eye, heading, pitch)
    )
}

/// A camera that is one pose and states no length.
fn still(heading: &str, pitch: &str, rest: &str) -> String {
    format!("camera: {{ pose: {}{rest} }}", pose(EYE, heading, pitch))
}

/// A moving camera of one span, with `rest` beside its spans.
fn camera_with(rest: &str) -> String {
    format!(
        "camera: {{ then: [ {{ pose: {}, until: 10 }} ], {rest} }}",
        pose("{ keys: [[0, { lon: 6.8, lat: 45.8, height_m: 4000 }], [10, { lon: 6.9, lat: 45.9, height_m: 4500 }]] }", "20", "20")
    )
}

fn two_spans(second: &str, rest: &str) -> String {
    format!(
        "camera: {{ then: [ {{ pose: {}, until: 5 }}, {{ pose: {}, until: 10{second} }} ]{rest} }}",
        pose(EYE, "20", "20"),
        pose("{ lon: 6.9, lat: 45.9, height_m: 5000 }", "90", "30"),
    )
}

/// A camera that follows the walk.
fn follow(subject: &str, heading: &str, pitch: &str, distance: &str, rest: &str) -> String {
    format!(
        "define: {{ {WALK} }}\ncamera: {{ then: [ {{ follow: {{ subject: {subject}, heading_deg: {heading}, pitch_deg: {pitch}, distance_m: {distance}{rest} }}, until: 10 }} ] }}"
    )
}

fn followed(heading: &str, rest: &str) -> String {
    follow("{ ref: walk }", heading, "30", "2000", rest)
}

fn gaze(offset: &str) -> String {
    followed("0", &format!(", look_at: {{ offset: {{ {offset} }} }}"))
}

fn subject(timed: &str) -> String {
    follow(timed, "0", "30", "2000", "")
}

const LINE: &str = "{ line: [[6.80, 45.80, 1000], [6.86, 45.82, 2000], [6.81, 45.86, 3000]] }";

fn timed(rest: &str) -> String {
    subject(&format!("{{ timed: {{ of: {LINE}, {rest} }} }}"))
}

/// A trail of the walk and a name at the peak.
fn layers(layers: &str) -> String {
    format!(
        "define: {{ {WALK}, {PEAK}, other: {{ timed: {{ of: {{ line: [[6.79, 45.81, 900], [6.84, 45.87, 1500]] }}, stops: [[0, 0], [1, 10]] }} }} }}\nlayers: [ {layers} ]"
    )
}

fn trail(rest: &str) -> String {
    layers(&format!(
        "{{ name: t, kind: trail, from: {{ ref: walk }}, {rest} }}"
    ))
}

const TRAIL: &str = "width_ln: 4, colour: \"#ff0000\"";

fn text(rest: &str) -> String {
    layers(&format!(
        "{{ name: n, kind: text, from: {{ ref: peak }}, {rest} }}"
    ))
}

const TEXT: &str = "text: \"Peak\", size_ln: 30, colour: \"#ffffff\"";

fn styled(rest: &str) -> String {
    text(&format!("{TEXT}, {rest}"))
}

const AERIAL: &str = "{ name: a, kind: imagery, from: { catalogue: example.aerial } }";
const BARE: &str = "{ name: b, kind: imagery, from: { catalogue: example.bare } }";

fn imagery(from: &str, rest: &str) -> String {
    format!("layers: [ {{ name: a, kind: imagery, from: {{ {from} }}{rest} }} ]")
}

fn tiles(rest: &str) -> String {
    imagery(
        &format!("tiles: {{ template: \"https://t.example/a/{{z}}/{{x}}/{{y}}.png\"{rest} }}"),
        "",
    )
}

/// A second imagery layer over the first.
fn second(rest: &str) -> String {
    format!("layers: [ {AERIAL}, {{ name: b, kind: imagery, from: {{ catalogue: example.bare }}{rest} }} ]")
}

const SERVED: &str = "asset-service: { service: ion, asset: 5 }";

fn tileset(from: &str, rest: &str) -> String {
    format!("layers: [ {{ name: c, kind: tileset, from: {{ {from} }}{rest} }} ]")
}

const RELIEF: &str = "url: \"https://t.example/a/layer.json\"";

fn ground(from: &str, rest: &str) -> String {
    format!("ground: {{ from: {{ {from} }}{rest} }}")
}

fn surveyed(survey: &str) -> String {
    ground(RELIEF, &format!(", surveyed: [ {survey} ]"))
}

const SURVEY: &str = "{ from: { catalogue: example.survey } }";

fn air(body: &str) -> String {
    format!("atmosphere: {{ {body} }}")
}

fn look(body: &str) -> String {
    format!("look: {{ {body} }}")
}

fn shade(body: &str) -> String {
    look(&format!("photo_shade: {{ {body} }}"))
}

fn picture(body: &str) -> String {
    format!("picture: {{ {body} }}")
}

fn sun(azimuth: &str, elevation: &str) -> String {
    format!(
        "sky: {{ sun: {{ azimuth_deg: {azimuth}, elevation_deg: {elevation} }}, stars: \"off\" }}"
    )
}

fn body(rest: &str) -> String {
    format!("sky: {{ bodies: [ {{ name: lamp, {rest} }} ] }}")
}

const LAMP: &str = "direction: { azimuth_deg: 220, elevation_deg: 35 }, radiance: 4, colour: \"#fff1dc\", size_deg: 3";

fn module(interface: &str, params: &str) -> String {
    format!("module: {{ from: {{ url: \"https://m.example/m.wasm\" }}, digest: \"{DIGEST}\", implements: {interface}{params} }}")
}

/// A camera that is a module, given `params` declared and `with` for them.
fn rig(params: &str, with: &str, rest: &str) -> String {
    let declared = module("pose-signal", &format!(", params: {{ {params} }}"));
    format!(
        "time: {{ at: \"2026-06-21T12:00:00Z\"{rest} }}\ndefine: {{ {WALK}, rig: {{ {declared} }} }}\ncamera: {{ use: rig, with: {{ {with} }}, until: 10 }}"
    )
}

fn given(param: &str, value: &str) -> String {
    rig(&format!("p: {param}"), &format!("p: {value}"), "")
}

fn rain(id: &str, version: &str, with: &str) -> String {
    format!(
        "define: {{ rain: {{ extension: {{ id: {id}, version: \"{version}\" }} }} }}\nlayers: [ {{ name: r, kind: extension, use: rain{with} }} ]"
    )
}

// ── The probes ──────────────────────────────────────────────────────────

pub(super) fn probes() -> Vec<Probe> {
    let mut probes = Vec::new();
    let mut add = |of: &'static str, context: &'static str, without: String, with: String| {
        probes.push(Probe {
            of,
            context,
            without,
            with,
            refused_by_the_language: false,
        });
    };
    let base = String::new;

    // The camera.
    add("Document.camera", "", base(), moving(EYE, "90", "30"));
    add(
        "Camera.pose",
        "a still camera",
        still("20", "20", ""),
        still("90", "30", ""),
    );
    add("CameraSpan.pose", "", base(), moving(EYE, "90", "30"));
    add(
        "Pose.eye",
        "",
        base(),
        moving("{ lon: 6.9, lat: 45.9, height_m: 5000 }", "20", "20"),
    );
    add("Pose.heading_deg", "", base(), moving(EYE, "90", "20"));
    add("Pose.pitch_deg", "", base(), moving(EYE, "20", "40"));
    add(
        "Pose.pitch_deg",
        "a still camera looking up",
        still("20", "10", ""),
        still("20", "-5", ""),
    );
    add(
        "Place.lon",
        "",
        base(),
        moving("{ lon: 7.0, lat: 45.8, height_m: 4000 }", "20", "20"),
    );
    add(
        "Place.lat",
        "",
        base(),
        moving("{ lon: 6.8, lat: 46.0, height_m: 4000 }", "20", "20"),
    );
    add(
        "Place.height_m",
        "",
        base(),
        moving("{ lon: 6.8, lat: 45.8, height_m: 6000 }", "20", "20"),
    );
    add("Camera.then", "", two_spans("", ""), base());
    add(
        "CameraSpan.until",
        "",
        base(),
        format!(
            "camera: {{ then: [ {{ pose: {}, until: 8 }} ] }}",
            pose(EYE, "20", "20")
        ),
    );
    add(
        "Camera.until",
        "a module camera",
        rig("", "", ""),
        rig("", "", "").replace(", until: 10 }", ", until: 8 }"),
    );
    add("Camera.follow", "a camera of no length", still("20", "20", ""), format!("define: {{ {WALK} }}\ncamera: {{ follow: {{ subject: {{ ref: walk }}, heading_deg: 0, pitch_deg: 30, distance_m: 2000 }} }}"));
    add("CameraSpan.follow", "", base(), followed("0", ""));
    add(
        "Camera.blend_s",
        "",
        two_spans("", ""),
        two_spans("", ", blend_s: 2"),
    );
    add(
        "CameraSpan.blend_s",
        "",
        two_spans("", ""),
        two_spans(", blend_s: 2", ""),
    );
    add(
        "Camera.field_deg",
        "a moving camera",
        camera_with("field_deg: 50"),
        camera_with("field_deg: 35"),
    );
    add(
        "Camera.field_deg",
        "a still camera",
        still("20", "20", ""),
        still("20", "20", ", field_deg: 35"),
    );
    add(
        "Camera.clear",
        "a moving camera",
        camera_with("blend_s: 0"),
        camera_with("clear: { clearance_m: 60, level: 12 }"),
    );
    add(
        "Clear.clearance_m",
        "",
        camera_with("clear: { clearance_m: 60, level: 12 }"),
        camera_with("clear: { clearance_m: 900, level: 12 }"),
    );
    add(
        "Clear.level",
        "",
        camera_with("clear: { clearance_m: 60, level: 12 }"),
        camera_with("clear: { clearance_m: 60, level: 10 }"),
    );
    add(
        "Clear.smooth_s",
        "",
        camera_with("clear: { clearance_m: 60, level: 12 }"),
        camera_with("clear: { clearance_m: 60, level: 12, smooth_s: 4 }"),
    );

    // A camera that follows.
    add(
        "Follow.subject",
        "",
        followed("0", ""),
        subject("{ lon: 6.9, lat: 45.9, height_m: 2000 }"),
    );
    add(
        "Follow.heading_deg",
        "",
        followed("0", ""),
        followed("90", ""),
    );
    add(
        "Follow.pitch_deg",
        "",
        followed("0", ""),
        follow("{ ref: walk }", "0", "60", "2000", ""),
    );
    add(
        "Follow.distance_m",
        "",
        followed("0", ""),
        follow("{ ref: walk }", "0", "30", "5000", ""),
    );
    add(
        "Follow.look_at",
        "",
        followed("0", ""),
        followed("0", ", look_at: { lon: 6.9, lat: 45.9, height_m: 2000 }"),
    );
    add(
        "Follow.smooth_s",
        "",
        followed("0", ""),
        followed("0", ", smooth_s: 4"),
    );
    add(
        "Offset.offset",
        "",
        followed("0", ""),
        gaze("of: subject, up_m: 500"),
    );
    add(
        "OffsetArgs.of",
        "",
        gaze("of: subject, up_m: 500"),
        gaze("of: { lon: 6.9, lat: 45.9, height_m: 2000 }, up_m: 500"),
    );
    add(
        "Subject=subject",
        "",
        gaze("of: { lon: 6.9, lat: 45.9, height_m: 2000 }, up_m: 500"),
        gaze("of: subject, up_m: 500"),
    );
    add(
        "OffsetArgs.up_m",
        "",
        gaze("of: subject, up_m: 100"),
        gaze("of: subject, up_m: 900"),
    );
    add(
        "OffsetArgs.east_m",
        "",
        gaze("of: subject, east_m: 100"),
        gaze("of: subject, east_m: 900"),
    );
    add(
        "OffsetArgs.north_m",
        "",
        gaze("of: subject, north_m: 100"),
        gaze("of: subject, north_m: 900"),
    );
    add(
        "OffsetArgs.ahead_m",
        "",
        gaze("of: subject, ahead_m: 100"),
        gaze("of: subject, ahead_m: 900"),
    );
    add(
        "OffsetArgs.right_m",
        "",
        gaze("of: subject, right_m: 100"),
        gaze("of: subject, right_m: 900"),
    );

    // A heading that turns, or follows a course.
    let turn = |args: &str| moving(EYE, &format!("{{ turn: {{ {args} }} }}"), "20");
    add("Turn.turn", "", base(), turn("from_deg: 0, rate_deg_s: 6"));
    add(
        "TurnArgs.from_deg",
        "",
        turn("from_deg: 0, rate_deg_s: 6"),
        turn("from_deg: 90, rate_deg_s: 6"),
    );
    add(
        "TurnArgs.rate_deg_s",
        "",
        turn("from_deg: 0, rate_deg_s: 6"),
        turn("from_deg: 0, rate_deg_s: 12"),
    );
    add(
        "TurnArgs.start_s",
        "",
        turn("from_deg: 0, rate_deg_s: 6"),
        turn("from_deg: 0, rate_deg_s: 6, start_s: 5"),
    );
    add(
        "TurnArgs.turns",
        "",
        turn("from_deg: 0, turns: 1, over_s: 10"),
        turn("from_deg: 0, turns: 2, over_s: 10"),
    );
    add(
        "TurnArgs.over_s",
        "",
        turn("from_deg: 0, turns: 1, over_s: 10"),
        turn("from_deg: 0, turns: 1, over_s: 5"),
    );
    let course = |of: &str, over: &str| {
        followed(&format!("{{ course: {{ of: {of}, over_m: {over} }} }}"), "")
    };
    add(
        "Course.course",
        "",
        followed("0", ""),
        course("{ ref: walk }", "500"),
    );
    add("CourseArgs.of", "", course("{ ref: walk }", "500"), course(&format!("{{ timed: {{ of: {{ line: [[6.8, 45.8, 1000], [6.7, 45.7, 1000]] }}, stops: [[0, 0], [1, 10]] }} }}"), "500"));
    add(
        "CourseArgs.over_m",
        "",
        course("{ ref: walk }", "100"),
        course("{ ref: walk }", "5000"),
    );

    // A line timed.
    add(
        "Timed.timed",
        "",
        followed("0", ""),
        timed("stops: [[0, 0], [1, 5]]"),
    );
    add("TimedArgs.of", "", timed("stops: [[0, 0], [1, 10]]"), subject("{ timed: { of: { line: [[6.8, 45.8, 1000], [6.7, 45.7, 1000]] }, stops: [[0, 0], [1, 10]] } }"));
    add(
        "TimedArgs.stops",
        "",
        timed("stops: [[0, 0], [1, 10]]"),
        timed("stops: [[0, 0], [1, 4]]"),
    );
    add(
        "TimedArgs.along",
        "",
        timed("along: { keys: [[0, 0], [10, 1]] }"),
        timed("along: { keys: [[0, 0], [5, 1]] }"),
    );
    add(
        "TimedArgs.along_m",
        "",
        timed("along_m: { keys: [[0, 0], [10, 1000]] }"),
        timed("along_m: { keys: [[0, 0], [10, 4000]] }"),
    );
    add(
        "AlongMetres.along_m",
        "",
        timed("stops: [[{ along_m: 1000 }, 0], [1, 10]]"),
        timed("stops: [[{ along_m: 3000 }, 0], [1, 10]]"),
    );
    add("Line.line", "", timed("stops: [[0, 0], [1, 10]]"), subject("{ timed: { of: { line: [[6.8, 45.8, 1000], [6.9, 45.9, 1000]] }, stops: [[0, 0], [1, 10]] } }"));

    // The operators of a number, on the camera's pitch.
    let pitch = |value: &str| moving(EYE, "20", value);
    add("Add.add", "", pitch("20"), pitch("{ add: [20, 10] }"));
    add(
        "Mul.mul",
        "",
        pitch("20"),
        pitch("{ mul: { of: 20, by: 1.5 } }"),
    );
    add(
        "MulArgs.of",
        "",
        pitch("{ mul: { of: 20, by: 1.5 } }"),
        pitch("{ mul: { of: 30, by: 1.5 } }"),
    );
    add(
        "MulArgs.by",
        "",
        pitch("{ mul: { of: 20, by: 1.5 } }"),
        pitch("{ mul: { of: 20, by: 2 } }"),
    );
    add(
        "Lerp.lerp",
        "",
        pitch("20"),
        pitch("{ lerp: { from: 10, to: 50, by: 0.75 } }"),
    );
    let lerp = |from: &str, to: &str, by: &str| {
        pitch(&format!(
            "{{ lerp: {{ from: {from}, to: {to}, by: {by} }} }}"
        ))
    };
    add(
        "LerpArgs.from",
        "",
        lerp("10", "50", "0.5"),
        lerp("20", "50", "0.5"),
    );
    add(
        "LerpArgs.to",
        "",
        lerp("10", "50", "0.5"),
        lerp("10", "60", "0.5"),
    );
    add(
        "LerpArgs.by",
        "",
        lerp("10", "50", "0.25"),
        lerp("10", "50", "0.75"),
    );
    add(
        "KeysNumber.keys",
        "",
        pitch("20"),
        pitch("{ keys: [[0, 10], [10, 40]] }"),
    );
    let eased = |ease: &str| {
        pitch(&format!(
            "{{ keys: [[0, 10, {ease}], [5, 40, {ease}], [10, 20]] }}"
        ))
    };
    add("Ease=linear", "", eased("smooth"), eased("linear"));
    add("Ease=smooth", "", eased("linear"), eased("smooth"));
    add("Ease=pass", "", eased("linear"), eased("pass"));
    add("Ease=step", "", eased("linear"), eased("step"));

    // Of an angle, on its heading.
    let heading = |value: &str| moving(EYE, value, "20");
    add("Add2.add", "", heading("20"), heading("{ add: [20, 60] }"));
    add(
        "Mul2.mul",
        "",
        heading("20"),
        heading("{ mul: { of: 20, by: 3 } }"),
    );
    add(
        "MulArgs2.of",
        "",
        heading("{ mul: { of: 20, by: 3 } }"),
        heading("{ mul: { of: 40, by: 3 } }"),
    );
    add(
        "MulArgs2.by",
        "",
        heading("{ mul: { of: 20, by: 3 } }"),
        heading("{ mul: { of: 20, by: 4 } }"),
    );
    let turned = |from: &str, to: &str, by: &str| {
        heading(&format!(
            "{{ lerp: {{ from: {from}, to: {to}, by: {by} }} }}"
        ))
    };
    add("Lerp2.lerp", "", heading("20"), turned("0", "90", "0.75"));
    add(
        "LerpArgs2.from",
        "",
        turned("0", "90", "0.5"),
        turned("30", "90", "0.5"),
    );
    add(
        "LerpArgs2.to",
        "",
        turned("0", "90", "0.5"),
        turned("0", "120", "0.5"),
    );
    add(
        "LerpArgs2.by",
        "",
        turned("0", "90", "0.25"),
        turned("0", "90", "0.75"),
    );
    add(
        "KeysAngle.keys",
        "",
        heading("20"),
        heading("{ keys: [[0, 20], [10, 90]] }"),
    );
    add("KeysPlace.keys", "", base(), moving("{ keys: [[0, { lon: 6.8, lat: 45.8, height_m: 4000 }], [10, { lon: 6.9, lat: 45.9, height_m: 5000 }]] }", "20", "20"));

    // Time.
    let time = |rest: &str| format!("time: {{ at: \"2026-06-21T12:00:00Z\"{rest} }}");
    add("Document.time", "", base(), time(", pace: 60"));
    add(
        "Time.at",
        "",
        base(),
        "time: { at: \"2026-12-21T07:00:00Z\" }".to_owned(),
    );
    add("Time.pace", "", base(), time(", pace: 60"));
    add(
        "KeysWhen.keys",
        "",
        time(", pace: { keys: [[0, 0], [10, 600]] }"),
        time(", pace: { keys: [[0, 0], [10, 3600]] }"),
    );
    let chaptered = |end: &str| {
        format!("time: {{ at: \"2026-06-21T12:00:00Z\", chapters: {{ end: {end} }} }}\ncamera: {{ then: [ {{ pose: {}, until: end }} ] }}", pose(EYE, "20", "20"))
    };
    add("Time.chapters", "", chaptered("10"), chaptered("8"));
    add(
        "Time.settle_s",
        "",
        time(", pace: 60"),
        time(", pace: 60, settle_s: 4"),
    );

    // The sky.
    add(
        "Document.sky",
        "",
        base(),
        "sky: { stars: \"off\" }".to_owned(),
    );
    add(
        "Sky.sun",
        "switched off",
        "sky: { sun: real }".to_owned(),
        "sky: { sun: \"off\" }".to_owned(),
    );
    add("Sky.sun", "set by hand", base(), sun("100", "30"));
    add(
        "Direction.azimuth_deg",
        "",
        sun("100", "30"),
        sun("200", "30"),
    );
    add(
        "Direction.azimuth_deg",
        "a Sun that moves by hand",
        sun("100", "30"),
        sun("{ keys: [[0, 100], [10, 200]] }", "30"),
    );
    add(
        "Direction.elevation_deg",
        "",
        sun("100", "30"),
        sun("100", "60"),
    );
    add(
        "Sky.moon",
        "",
        "sky: { moon: real }".to_owned(),
        "sky: { moon: \"off\" }".to_owned(),
    );
    add(
        "Sky.stars",
        "",
        "sky: { stars: \"on\" }".to_owned(),
        "sky: { stars: \"off\" }".to_owned(),
    );
    add(
        "Ephemeris=off",
        "",
        "sky: { moon: real }".to_owned(),
        "sky: { moon: \"off\" }".to_owned(),
    );
    add(
        "Ephemeris=real",
        "",
        "sky: { moon: \"off\" }".to_owned(),
        "sky: { moon: real }".to_owned(),
    );
    add(
        "Switch=off",
        "",
        "sky: { stars: \"on\" }".to_owned(),
        "sky: { stars: \"off\" }".to_owned(),
    );
    add(
        "Switch=on",
        "",
        "sky: { stars: \"off\" }".to_owned(),
        "sky: { stars: \"on\" }".to_owned(),
    );
    add("Sky.bodies", "", base(), body(LAMP));
    add("ConstantBody.name", "", base(), body(LAMP));
    add("ConstantBody.direction", "", base(), body(LAMP));
    add("ConstantBody.radiance", "", base(), body(LAMP));
    add("ConstantBody.colour", "", base(), body(LAMP));
    add("ConstantBody.size_deg", "", base(), body(LAMP));
    let brought = body(&format!(
        "{}, with: {{ p: 1 }}",
        module("body", ", params: { p: number }")
    ));
    add("BroughtBody.name", "", base(), brought.clone());
    add("BroughtBody.module", "", base(), brought.clone());
    add("BroughtBody.with", "", base(), brought.clone());
    add("Interface=body", "", base(), brought);
    let backdrop = format!("sky: {{ backdrop: {{ {} }} }}", module("backdrop", ""));
    add("Sky.backdrop", "", base(), backdrop.clone());
    add("Interface=backdrop", "", base(), backdrop);

    // The air.
    add(
        "Document.atmosphere",
        "",
        air("use: clear"),
        air("use: hazy"),
    );
    add(
        "Off=off",
        "",
        air("use: clear"),
        "atmosphere: \"off\"".to_owned(),
    );
    add("Air.use", "", air("use: clear"), air("use: hazy"));
    add("Preset=clear", "", air("use: hazy"), air("use: clear"));
    add("Preset=hazy", "", air("use: clear"), air("use: hazy"));
    add("Air.clarity", "", air("clarity: 1"), air("clarity: 0"));
    add(
        "Air.clarity",
        "changing as it plays",
        air("clarity: 1"),
        air("clarity: { keys: [[0, 1], [10, 0]] }"),
    );
    add(
        "Air.refraction",
        "",
        air("refraction: \"off\""),
        air("refraction: \"on\""),
    );
    add(
        "Air.aerial_perspective",
        "",
        air("aerial_perspective: \"on\""),
        air("aerial_perspective: \"off\""),
    );
    add(
        "Air.haze",
        "",
        air("use: clear"),
        air("haze: { density: 0.3, top_m: 1800 }"),
    );
    add(
        "Haze.density",
        "",
        air("use: clear"),
        air("haze: { density: 0.3, top_m: 1800 }"),
    );
    add(
        "Haze.top_m",
        "",
        air("use: clear"),
        air("haze: { density: 0.3, top_m: 1800 }"),
    );
    add(
        "Air.towns",
        "",
        air("use: clear"),
        air("towns: { glow: 2 }"),
    );
    add(
        "Towns.glow",
        "",
        air("use: clear"),
        air("towns: { glow: 2 }"),
    );
    let medium = air(&format!(
        "medium: {{ {}, with: {{ p: 1 }} }}",
        module("medium", ", params: { p: number }")
    ));
    add("Air.medium", "", base(), medium.clone());
    add("Brought.module", "", base(), medium.clone());
    add("Brought.with", "", base(), medium.clone());
    add("Interface=medium", "", base(), medium);
    let whole = air(&format!("air: {{ {} }}", module("air", "")));
    add("Air.air", "", base(), whole.clone());
    add("Interface=air", "", base(), whole);

    // The look.
    add(
        "Document.look",
        "",
        look("contrast: 1"),
        look("contrast: 1.3"),
    );
    add(
        "Look.contrast",
        "",
        look("contrast: 1"),
        look("contrast: 1.3"),
    );
    add(
        "Look.contrast",
        "changing as it plays",
        look("contrast: 1"),
        look("contrast: { keys: [[0, 1], [10, 1.3]] }"),
    );
    add(
        "Look.saturation",
        "",
        look("saturation: 1"),
        look("saturation: 0.5"),
    );
    add(
        "Look.saturation",
        "changing as it plays",
        look("saturation: 1"),
        look("saturation: { keys: [[0, 1], [10, 0.5]] }"),
    );
    add(
        "Look.exposure_ev",
        "",
        look("exposure_ev: 0"),
        look("exposure_ev: 1"),
    );
    add(
        "Look.exposure_ev",
        "changing as it plays",
        look("exposure_ev: 0"),
        look("exposure_ev: { keys: [[0, 0], [10, 1]] }"),
    );
    add(
        "Auto=auto",
        "",
        look("exposure_ev: 2.5"),
        look("exposure_ev: auto"),
    );
    add(
        "Look.compensation_ev",
        "",
        look("compensation_ev: 0"),
        look("compensation_ev: 1"),
    );
    add(
        "Look.compensation_ev",
        "changing as it plays",
        look("compensation_ev: 0"),
        look("compensation_ev: { keys: [[0, 0], [10, 1]] }"),
    );
    add(
        "Look.white_balance",
        "",
        look("white_balance: daylight"),
        look("white_balance: [1, 0.9, 0.8]"),
    );
    add(
        "Daylight=daylight",
        "",
        look("white_balance: [1, 0.9, 0.8]"),
        look("white_balance: daylight"),
    );
    add("Look.ground", "", look("ground: lit"), look("ground: flat"));
    add(
        "GroundLight=flat",
        "",
        look("ground: lit"),
        look("ground: flat"),
    );
    add(
        "GroundLight=lit",
        "",
        look("ground: flat"),
        look("ground: lit"),
    );
    add(
        "Look.photo_shade",
        "",
        look("contrast: 1"),
        look("contrast: 1, photo_shade: {}"),
    );
    add(
        "PhotoShade.own_facing",
        "",
        shade("own_facing: 0.2"),
        shade("own_facing: 0.9"),
    );
    add(
        "PhotoShade.most_gain",
        "",
        shade("most_gain: 1.2"),
        shade("most_gain: 2"),
    );
    add(
        "PhotoShade.shade_tint",
        "",
        shade("shade_tint: 0.2"),
        shade("shade_tint: 0.9"),
    );
    add(
        "PhotoShade.sunlit_tint",
        "",
        shade("sunlit_tint: 0.2"),
        shade("sunlit_tint: 0.9"),
    );
    add(
        "PhotoShade.light_colour",
        "",
        shade("light_colour: 0.2"),
        shade("light_colour: 0.9"),
    );
    add(
        "PhotoShade.reference_facing",
        "",
        shade("reference_facing: 0.2"),
        shade("reference_facing: 0.9"),
    );
    add(
        "PhotoShade.terminator",
        "",
        shade("terminator: 0.2"),
        shade("terminator: 0.9"),
    );
    add(
        "PhotoShade.highlight",
        "",
        shade("highlight: [0.5, 1]"),
        shade("highlight: [0.8, 1.3]"),
    );

    // The picture.
    add("Document.picture", "", base(), picture("width_px: 640"));
    add(
        "Picture.width_px",
        "",
        picture("samples: 1"),
        picture("samples: 1, width_px: 640"),
    );
    add(
        "Picture.height_px",
        "",
        picture("samples: 1"),
        picture("samples: 1, height_px: 360"),
    );
    add(
        "Picture.fps",
        "",
        picture("samples: 1"),
        picture("samples: 1, fps: 24"),
    );
    add(
        "Picture.samples",
        "",
        picture("samples: 1"),
        picture("samples: 3"),
    );
    add(
        "Picture.error_px",
        "",
        picture("error_px: 4"),
        picture("error_px: 32"),
    );
    add(
        "Picture.encode",
        "",
        picture("samples: 1"),
        picture("samples: 1, encode: { codec: av1 }"),
    );
    add(
        "Encode.codec",
        "",
        picture("encode: { codec: h264 }"),
        picture("encode: { codec: av1 }"),
    );
    add(
        "Encode.mbps",
        "",
        picture("encode: { mbps: 8 }"),
        picture("encode: { mbps: 30 }"),
    );

    // The ground.
    let relief = ground(RELIEF, "");
    add("Document.ground", "", base(), relief.clone());
    add(
        "Ground.from",
        "",
        relief.clone(),
        ground("url: \"https://t.example/b/layer.json\"", ""),
    );
    add("Provider.url", "the ground", base(), relief.clone());
    add(
        "Provider.catalogue",
        "the ground",
        relief.clone(),
        ground("catalogue: example.relief", ""),
    );
    add(
        "Provider.asset-service",
        "the ground",
        relief.clone(),
        ground("asset-service: { service: ion, asset: 7 }", ""),
    );
    add(
        "AssetService.asset",
        "",
        ground("asset-service: { service: ion, asset: 7 }", ""),
        ground("asset-service: { service: ion, asset: 8 }", ""),
    );
    add(
        "AssetService.service",
        "one the host has not",
        ground("asset-service: { service: ion, asset: 7 }", ""),
        ground("asset-service: { service: other, asset: 7 }", ""),
    );
    add(
        "Ground.attribution",
        "",
        relief.clone(),
        ground(RELIEF, ", attribution: \"(c) Relief\""),
    );
    add(
        "Ground.credential",
        "",
        relief.clone(),
        ground(RELIEF, ", credential: KEY"),
    );
    add("Ground.surveyed", "", relief.clone(), surveyed(SURVEY));
    add(
        "Surveyed.from",
        "",
        surveyed(SURVEY),
        surveyed("{ from: { catalogue: example.survey2 } }"),
    );
    add(
        "Surveyed.attribution",
        "",
        surveyed(SURVEY),
        surveyed("{ from: { catalogue: example.survey }, attribution: \"(c) S\" }"),
    );
    add(
        "Surveyed.credential",
        "",
        surveyed(SURVEY),
        surveyed("{ from: { catalogue: example.survey }, credential: KEY }"),
    );

    // Imagery.
    let aerial = format!("layers: [ {AERIAL} ]");
    add("Document.layers", "", base(), aerial.clone());
    add("LayerKind=imagery", "", base(), aerial.clone());
    add("Layer.kind", "", base(), aerial.clone());
    add(
        "Layer.from",
        "an imagery layer",
        aerial.clone(),
        format!("layers: [ {BARE} ]"),
    );
    add(
        "Provider.catalogue",
        "an imagery layer",
        base(),
        aerial.clone(),
    );
    add(
        "Provider.asset-service",
        "an imagery layer",
        aerial.clone(),
        imagery(SERVED, ""),
    );
    add("Provider.tiles", "", aerial.clone(), tiles(""));
    add(
        "Tiles.template",
        "",
        tiles(""),
        imagery(
            "tiles: { template: \"https://t.example/b/{z}/{x}/{y}.png\" }",
            "",
        ),
    );
    add("Tiles.scheme", "", tiles(""), tiles(", scheme: geographic"));
    add(
        "Scheme=geographic",
        "",
        tiles(", scheme: webmercator"),
        tiles(", scheme: geographic"),
    );
    add(
        "Scheme=webmercator",
        "",
        tiles(", scheme: geographic"),
        tiles(", scheme: webmercator"),
    );
    add(
        "Tiles.levels",
        "",
        tiles(", levels: [0, 19]"),
        tiles(", levels: [0, 12]"),
    );
    add(
        "Tiles.levels",
        "a first level that is not 0",
        tiles(", levels: [0, 12]"),
        tiles(", levels: [3, 12]"),
    );
    add(
        "Layer.pictures",
        "",
        imagery("catalogue: example.aerial", ", pictures: photograph"),
        imagery("catalogue: example.aerial", ", pictures: reflectance"),
    );
    add(
        "Pictures=reflectance",
        "",
        imagery("catalogue: example.aerial", ", pictures: photograph"),
        imagery("catalogue: example.aerial", ", pictures: reflectance"),
    );
    add(
        "Pictures=photograph",
        "",
        imagery("catalogue: example.aerial", ", pictures: reflectance"),
        imagery("catalogue: example.aerial", ", pictures: photograph"),
    );
    add(
        "Layer.attribution",
        "an imagery layer",
        aerial.clone(),
        imagery("catalogue: example.aerial", ", attribution: \"(c) A\""),
    );
    add(
        "Layer.credential",
        "an imagery layer",
        aerial.clone(),
        imagery("catalogue: example.aerial", ", credential: KEY"),
    );
    add(
        "Layer.visible",
        "an imagery layer switched off",
        aerial.clone(),
        imagery("catalogue: example.aerial", ", visible: false"),
    );
    add(
        "Layer.visible",
        "a second imagery layer switched off",
        aerial.clone(),
        second(", visible: false"),
    );
    add(
        "Layer.from",
        "a second imagery layer",
        aerial.clone(),
        second(""),
    );
    add(
        "Layer.opacity",
        "a second imagery layer",
        second(", opacity: 0.2"),
        second(", opacity: 0.8"),
    );
    add(
        "During.fade_s",
        "a second imagery layer",
        aerial.clone(),
        second(", visible: { from: 2, for_s: 6, fade_s: 1 }"),
    );

    // What is shown for a time of the film.
    let shown = |visible: &str| styled(&format!("visible: {{ {visible} }}"));
    add(
        "Layer.visible",
        "a name shown for a time",
        text(TEXT),
        shown("from: 2, for_s: 3"),
    );
    add(
        "During.from",
        "a name",
        shown("from: 1, for_s: 3"),
        shown("from: 6, for_s: 3"),
    );
    add(
        "During.for_s",
        "a name",
        shown("from: 1, for_s: 2"),
        shown("from: 1, for_s: 8"),
    );
    let near = |of: &str, within: &str, for_s: &str| {
        shown(&format!(
            "near: {{ ref: {of} }}, within_m: {within}, for_s: {for_s}"
        ))
    };
    add(
        "Near.near",
        "",
        near("walk", "3000", "2"),
        near("other", "3000", "2"),
    );
    add(
        "Near.within_m",
        "",
        near("walk", "10", "3"),
        near("walk", "50000", "3"),
    );
    add(
        "Near.for_s",
        "",
        near("walk", "50000", "1"),
        near("walk", "50000", "8"),
    );

    // Routes and names.
    add(
        "Document.define",
        "",
        trail(TRAIL),
        layers(&format!(
            "{{ name: t, kind: trail, from: {{ ref: other }}, {TRAIL} }}"
        )),
    );
    add("LayerKind=trail", "", base(), trail(TRAIL));
    add(
        "Provider.ref",
        "a route",
        trail(TRAIL),
        layers(&format!(
            "{{ name: t, kind: trail, from: {{ ref: other }}, {TRAIL} }}"
        )),
    );
    add(
        "Ref.ref",
        "",
        trail(TRAIL),
        layers(&format!(
            "{{ name: t, kind: trail, from: {{ ref: other }}, {TRAIL} }}"
        )),
    );
    add(
        "Layer.width_ln",
        "",
        trail(TRAIL),
        trail("width_ln: 12, colour: \"#ff0000\""),
    );
    add(
        "Layer.colour",
        "a route",
        trail(TRAIL),
        trail("width_ln: 4, colour: \"#00ff00\""),
    );
    add("LayerKind=text", "", base(), text(TEXT));
    add(
        "Layer.text",
        "",
        text(TEXT),
        text("text: \"Summit\", size_ln: 30, colour: \"#ffffff\""),
    );
    add(
        "Layer.size_ln",
        "",
        text(TEXT),
        text("text: \"Peak\", size_ln: 60, colour: \"#ffffff\""),
    );
    add(
        "Layer.colour",
        "a name",
        text(TEXT),
        text("text: \"Peak\", size_ln: 30, colour: \"#00ff00\""),
    );
    add("Layer.under", "", text(TEXT), styled("under: \"2500 m\""));
    add(
        "Layer.stalk",
        "",
        text(TEXT),
        styled("stalk: { length_ln: 60 }"),
    );
    add(
        "Stalk.length_ln",
        "",
        styled("stalk: { length_ln: 40 }"),
        styled("stalk: { length_ln: 90 }"),
    );
    add(
        "Stalk.width_ln",
        "",
        styled("stalk: { length_ln: 40 }"),
        styled("stalk: { length_ln: 40, width_ln: 9 }"),
    );
    let got = |field: &str| {
        text(&format!(
            "text: {{ get: {field} }}, size_ln: 30, colour: \"#ffffff\""
        ))
    };
    add("Get.get", "", got("name"), got("altitude_m"));
    add("Field=name", "", got("altitude_m"), got("name"));
    add("Field=altitude_m", "", got("name"), got("altitude_m"));
    let place = |peak: &str| {
        format!("define: {{ peak: {{ {peak} }} }}\nlayers: [ {{ name: n, kind: text, from: {{ ref: peak }}, text: {{ get: name }}, size_ln: 30, colour: \"#ffffff\" }} ]")
    };
    let here = "lon: 6.81, lat: 45.83, height_m: 2500, name: Peak";
    add(
        "NamedPlace.lon",
        "",
        place(here),
        place("lon: 6.82, lat: 45.83, height_m: 2500, name: Peak"),
    );
    add(
        "NamedPlace.lat",
        "",
        place(here),
        place("lon: 6.81, lat: 45.84, height_m: 2500, name: Peak"),
    );
    add(
        "NamedPlace.height_m",
        "",
        place(here),
        place("lon: 6.81, lat: 45.83, height_m: 3000, name: Peak"),
    );
    add(
        "NamedPlace.name",
        "",
        place(here),
        place("lon: 6.81, lat: 45.83, height_m: 2500, name: Top"),
    );

    // 3D Tiles.
    let city = tileset(SERVED, "");
    add("LayerKind=tileset", "", base(), city.clone());
    add("Provider.asset-service", "a tileset", base(), city.clone());
    add(
        "Provider.url",
        "a tileset",
        city.clone(),
        tileset("url: \"https://t.example/tileset.json\"", ""),
    );
    add(
        "Provider.catalogue",
        "a tileset",
        city.clone(),
        tileset("catalogue: example.mesh", ""),
    );
    add(
        "Layer.from",
        "a tileset",
        city.clone(),
        tileset("asset-service: { service: ion, asset: 6 }", ""),
    );
    add("Layer.from", "a second tileset", city.clone(), format!("layers: [ {{ name: c, kind: tileset, from: {{ {SERVED} }} }}, {{ name: d, kind: tileset, from: {{ asset-service: {{ service: ion, asset: 6 }} }} }} ]"));
    add(
        "Layer.detail",
        "",
        city.clone(),
        tileset(SERVED, ", detail: 2"),
    );
    add(
        "Layer.ground",
        "",
        tileset(SERVED, ", ground: replaced"),
        tileset(SERVED, ", ground: kept"),
    );
    add(
        "TilesetGround=kept",
        "",
        tileset(SERVED, ", ground: replaced"),
        tileset(SERVED, ", ground: kept"),
    );
    add(
        "TilesetGround=replaced",
        "",
        base(),
        tileset(SERVED, ", ground: replaced"),
    );
    add(
        "Layer.visible",
        "a tileset switched off",
        city.clone(),
        tileset(SERVED, ", visible: false"),
    );
    add(
        "Layer.attribution",
        "a tileset",
        city.clone(),
        tileset(SERVED, ", attribution: \"(c) C\""),
    );
    add(
        "Layer.credential",
        "a tileset",
        city.clone(),
        tileset(SERVED, ", credential: KEY"),
    );

    // A host's extension.
    let shower = rain("example.rain", "1", ", with: { amount: 1 }");
    add("LayerKind=extension", "", base(), shower.clone());
    add("Layer.use", "", base(), shower.clone());
    add("Layer.with", "", base(), shower.clone());
    add("ExtensionDefinition.extension", "", base(), shower.clone());
    add("ExtensionId.id", "", base(), shower.clone());
    add("ExtensionId.version", "", base(), shower);

    // A module, and a camera that is one.
    add("Camera.use", "", base(), rig("", "", ""));
    add("ModuleDefinition.module", "", base(), rig("", "", ""));
    add("Interface=pose-signal", "", base(), rig("", "", ""));
    let other = rig("", "", "").replace(DIGEST, &format!("sha256:{}", "8".repeat(64)));
    add("Module.digest", "", other, rig("", "", ""));
    add(
        "Camera.with",
        "",
        given("number", "1"),
        given("number", "2"),
    );
    add(
        "ParamType=number",
        "",
        given("number", "1"),
        given("number", "2"),
    );
    add(
        "ParamType=angle",
        "",
        given("angle", "1"),
        given("angle", "2"),
    );
    add(
        "ParamType=bool",
        "",
        given("bool", "true"),
        given("bool", "false"),
    );
    add(
        "ParamType=text",
        "",
        given("text", "\"a\""),
        given("text", "\"b\""),
    );
    add(
        "ParamType=colour",
        "",
        given("colour", "\"#ff0000\""),
        given("colour", "\"#00ff00\""),
    );
    add(
        "ParamType=data",
        "",
        given("data", "[1]"),
        given("data", "[2]"),
    );
    let input = |of: &str| {
        format!(
            "{}, inputs: {{ subject: {{ ref: {of} }} }}, until: 10 }}",
            rig("", "", "").trim_end_matches(", until: 10 }")
        )
        .replace(
            "define: { ",
            "define: { other: { lon: 1, lat: 1, height_m: 1 }, ",
        )
    };
    add("Camera.inputs", "", input("walk"), input("other"));
    let paced = |rest: &str| rig("", "", rest);
    add(
        "Time.pace",
        "the camera module's",
        paced(""),
        paced(", pace: { use: rig }"),
    );
    add("UsePace.use", "", paced(""), paced(", pace: { use: rig }"));

    // The operators of a place, which the language knows and does not read.
    let mut unread = |of: &'static str, eye: &str| {
        probes.push(Probe {
            of,
            context: "",
            without: String::new(),
            with: moving(eye, "20", "20"),
            refused_by_the_language: true,
        });
    };
    let sum = format!("{{ add: [{EYE}, {EYE}] }}");
    let scaled = format!("{{ mul: {{ of: {EYE}, by: 2 }} }}");
    let shared = format!("{{ lerp: {{ from: {EYE}, to: {EYE}, by: 0.5 }} }}");
    unread("Add3.add", &sum);
    unread("Mul3.mul", &scaled);
    unread("MulArgs3.of", &scaled);
    unread("MulArgs3.by", &scaled);
    unread("Lerp3.lerp", &shared);
    unread("LerpArgs3.from", &shared);
    unread("LerpArgs3.to", &shared);
    unread("LerpArgs3.by", &shared);

    probes
}
