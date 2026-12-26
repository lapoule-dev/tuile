// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Every refusal, each at the node it names.

#![allow(clippy::unwrap_used, clippy::panic)]

use tuile_scene::{from_json, from_yaml, ErrorKind, Notation, SceneError};

fn yaml(text: &str) -> SceneError {
    match from_yaml(text) {
        Ok(document) => panic!("accepted: {document:?}"),
        Err(error) => error,
    }
}

fn json(text: &str) -> SceneError {
    match from_json(text) {
        Ok(document) => panic!("accepted: {document:?}"),
        Err(error) => error,
    }
}

#[test]
fn text_that_is_not_well_formed() {
    let e = json("{\"scene\": 0,");
    assert!(
        matches!(
            e.kind,
            ErrorKind::Syntax {
                notation: Notation::Json,
                line: 1,
                ..
            }
        ),
        "{e}"
    );
    let e = yaml("scene: [0\n");
    assert!(
        matches!(
            e.kind,
            ErrorKind::Syntax {
                notation: Notation::Yaml,
                ..
            }
        ),
        "{e}"
    );
}

#[test]
fn a_key_written_twice_in_either_notation() {
    let e = json(r#"{"scene": 0, "look": {"contrast": 1, "contrast": 2}}"#);
    assert_eq!(e.path.pointer(), "/look");
    assert_eq!(
        e.kind,
        ErrorKind::DuplicateKey {
            key: "contrast".into()
        }
    );
    let e = yaml("scene: 0\nlook:\n  contrast: 1\n  contrast: 2\n");
    assert_eq!(e.path.pointer(), "/look");
    assert_eq!(
        e.kind,
        ErrorKind::DuplicateKey {
            key: "contrast".into()
        }
    );
    let e = json(r#"{"scene": 0, "scene": 0}"#);
    assert!(e.path.is_root());
}

#[test]
fn yaml_beyond_the_profile() {
    let e = yaml("scene: 0\nlook: &a { contrast: 1 }\n");
    assert_eq!(
        (e.path.pointer().as_str(), e.kind),
        ("/look", ErrorKind::YamlAnchor)
    );
    let e = yaml("scene: 0\nlook:\n  <<: { contrast: 1 }\n");
    assert_eq!(
        (e.path.pointer().as_str(), e.kind),
        ("/look", ErrorKind::YamlAnchor)
    );
    let e = yaml("scene: !!int 0\n");
    assert_eq!(
        (e.path.pointer().as_str(), e.kind),
        ("/scene", ErrorKind::YamlTag)
    );
    let e = yaml("scene: 0\n---\nscene: 0\n");
    assert_eq!(e.kind, ErrorKind::YamlMultipleDocuments);
    let e = yaml("scene: 0\n? [a, b]\n: 1\n");
    assert_eq!(e.kind, ErrorKind::YamlComplexKey);
    let e = yaml("scene: 0\nlook:\n  contrast: .inf\n");
    assert_eq!(e.path.pointer(), "/look/contrast");
    assert_eq!(
        e.kind,
        ErrorKind::NotFinite {
            text: ".inf".into()
        }
    );
    let deep = format!("scene: 0\nlook: {}{}\n", "[".repeat(200), "]".repeat(200));
    assert!(matches!(yaml(&deep).kind, ErrorKind::TooDeep { .. }));
}

/// The profile reads `yes`, `on` and `off` as strings: a boolean where a word
/// is expected is refused, and `yes` is not a word of the Moon's.
#[test]
fn the_core_schema_keeps_words_words() {
    let e = yaml("scene: 0\nsky:\n  moon: yes\n");
    assert_eq!(e.path.pointer(), "/sky/moon");
    assert!(matches!(e.kind, ErrorKind::UnknownWord { ref found, .. } if found == "yes"));
    let e = json(r#"{"scene": 0, "sky": {"stars": true}}"#);
    assert_eq!(e.path.pointer(), "/sky/stars");
    assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
    let e = yaml("scene: 0\natmosphere: on\n");
    assert_eq!(e.path.pointer(), "/atmosphere");
    assert!(matches!(e.kind, ErrorKind::UnknownWord { .. }), "{e}");
}

#[test]
fn unknown_fields_and_parts_not_in_this_version() {
    let e = yaml("scene: 0\nlook:\n  contrst: 1\n");
    assert_eq!(e.path.pointer(), "/look/contrst");
    assert!(matches!(e.kind, ErrorKind::UnknownField { ref field, .. } if field == "contrst"));
    for part in ["define", "import", "needs"] {
        let e = yaml(&format!("scene: 0\n{part}: {{}}\n"));
        assert_eq!(e.path.pointer(), format!("/{part}"));
        assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    }
    for what in ["clouds", "rain", "fog"] {
        let e = yaml(&format!("scene: 0\natmosphere:\n  {what}: {{}}\n"));
        assert_eq!(e.path.pointer(), format!("/atmosphere/{what}"));
        assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    }
}

#[test]
fn the_version_first() {
    let e = yaml("look: {}\n");
    assert_eq!(e.kind, ErrorKind::Missing { field: "scene" });
    let e = yaml("scene: 1\ndefine: {}\n");
    assert_eq!(e.path.pointer(), "/scene");
    assert!(
        matches!(e.kind, ErrorKind::UnsupportedVersion { supported: 0, .. }),
        "{e}"
    );
    let e = yaml("scene: \"0\"\n");
    assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
    let e = yaml("");
    assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
}

#[test]
fn nothing_is_null() {
    let e = yaml("scene: 0\nlook:\n");
    assert_eq!(e.path.pointer(), "/look");
    assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
    let e = json(r#"{"scene": 0, "look": {"contrast": null}}"#);
    assert_eq!(e.path.pointer(), "/look/contrast");
}

#[test]
fn a_number_where_a_string_is_written_is_told_to_be_quoted() {
    let e = yaml("scene: 0\natmosphere:\n  use: 1.0\n");
    assert_eq!(e.path.pointer(), "/atmosphere/use");
    assert!(matches!(e.kind, ErrorKind::NumberForString { .. }), "{e}");
}

#[test]
fn numbers_outside_the_engines_ranges() {
    let e = yaml("scene: 0\nlook:\n  saturation: 5\n");
    assert_eq!(e.path.pointer(), "/look/saturation");
    assert!(
        matches!(
            e.kind,
            ErrorKind::OutOfRange {
                value: 5.0,
                bound: "TUILE_LOOK_SATURATION",
                ..
            }
        ),
        "{e}"
    );
    // A key's value, named by its place in the keys.
    let e = yaml("scene: 0\nlook:\n  contrast: { keys: [[0, 1], [10, 9]] }\n");
    assert_eq!(e.path.pointer(), "/look/contrast/keys/1/1");
    // A channel, named by its index.
    let e = yaml("scene: 0\nlook:\n  white_balance: [1, 1, 0]\n");
    assert_eq!(e.path.pointer(), "/look/white_balance/2");
    let e = yaml("scene: 0\natmosphere:\n  clarity: 1.5\n");
    assert_eq!(e.path.pointer(), "/atmosphere/clarity");
    let e = yaml("scene: 0\nsky:\n  sun: { azimuth_deg: 10, elevation_deg: 91 }\n");
    assert_eq!(e.path.pointer(), "/sky/sun/elevation_deg");
    let e = yaml("scene: 0\natmosphere:\n  haze: { density: -1, top_m: 1800 }\n");
    assert_eq!(e.path.pointer(), "/atmosphere/haze/density");
}

#[test]
fn expressions_beyond_keys() {
    let e = yaml("scene: 0\nlook:\n  contrast: { keys: [[0, 1]], ease: linear }\n");
    assert_eq!(e.path.pointer(), "/look/contrast");
    assert_eq!(e.kind, ErrorKind::NotAnExpression { count: 2 });
    let e = yaml("scene: 0\nlook:\n  contrast: { lerp: [1, 2, 0.5] }\n");
    assert_eq!(e.path.pointer(), "/look/contrast/lerp");
    assert_eq!(
        e.kind,
        ErrorKind::OperatorNotInThisVersion {
            name: "lerp".into()
        }
    );
    let e = yaml("scene: 0\nlook:\n  contrast: { wobble: 1 }\n");
    assert_eq!(e.path.pointer(), "/look/contrast/wobble");
    assert_eq!(
        e.kind,
        ErrorKind::UnknownOperator {
            name: "wobble".into()
        }
    );
    let e = yaml("scene: 0\nlook:\n  contrast: { keys: [] }\n");
    assert_eq!(e.path.pointer(), "/look/contrast/keys");
    assert_eq!(e.kind, ErrorKind::EmptyKeys);
    let e = yaml("scene: 0\nlook:\n  contrast: { keys: [[0, 1, 2]] }\n");
    assert_eq!(e.path.pointer(), "/look/contrast/keys/0");
    assert_eq!(e.kind, ErrorKind::NotAPair);
    let e = yaml("scene: 0\nlook:\n  contrast: { keys: [[1, 1], [1, 2]] }\n");
    assert_eq!(e.path.pointer(), "/look/contrast/keys/1/0");
    assert_eq!(
        e.kind,
        ErrorKind::KeysOutOfOrder {
            previous: 1.0,
            time: 1.0
        }
    );
}

#[test]
fn two_keys_that_say_the_same_thing() {
    let module = |interface: &str| {
        format!(
            "{{ module: {{ from: {{ url: \"https://m.example/a.wasm\" }}, digest: \"sha256:{}\", implements: {interface} }} }}",
            "0".repeat(64)
        )
    };
    let e = yaml(&format!(
        "scene: 0\natmosphere:\n  use: clear\n  air: {}\n",
        module("air")
    ));
    assert_eq!(e.path.pointer(), "/atmosphere/use");
    assert_eq!(
        e.kind,
        ErrorKind::Conflict {
            other: "/atmosphere/air".into()
        }
    );
    let e = yaml(&format!(
        "scene: 0\natmosphere:\n  clarity: 0.5\n  medium: {}\n",
        module("medium")
    ));
    assert_eq!(e.path.pointer(), "/atmosphere/clarity");
    assert_eq!(
        e.kind,
        ErrorKind::Conflict {
            other: "/atmosphere/medium".into()
        }
    );
    let e = yaml(&format!(
        "scene: 0\nsky:\n  stars: on\n  backdrop: {}\n",
        module("backdrop")
    ));
    assert_eq!(e.path.pointer(), "/sky/stars");
    assert_eq!(
        e.kind,
        ErrorKind::Conflict {
            other: "/sky/backdrop".into()
        }
    );
}

#[test]
fn an_instant_that_is_not_one() {
    let e = yaml("scene: 0\ntime:\n  at: tomorrow\n");
    assert_eq!(e.path.pointer(), "/time/at");
    assert!(matches!(e.kind, ErrorKind::BadInstant { .. }), "{e}");
}

/// A body, its name and its module.
fn bodies(items: &str) -> String {
    format!("scene: 0\nsky:\n  bodies:\n{items}")
}

const KEY_LIGHT: &str = "    - { name: key, direction: { azimuth_deg: 220, elevation_deg: 35 }, radiance: 4, colour: \"#fff1dc\", size_deg: 3 }\n";

#[test]
fn bodies_and_modules_badly_declared() {
    let e = yaml(&bodies(&KEY_LIGHT.replace("#fff1dc", "#fff")));
    assert_eq!(e.path.pointer(), "/sky/bodies/0/colour");
    assert_eq!(
        e.kind,
        ErrorKind::BadColour {
            text: "#fff".into()
        }
    );

    let e = yaml(&bodies(&format!("{KEY_LIGHT}{KEY_LIGHT}")));
    assert_eq!(e.path.pointer(), "/sky/bodies/1/name");
    assert_eq!(e.kind, ErrorKind::DuplicateName { name: "key".into() });

    let brought = |digest: &str, implements: &str, with: &str| {
        bodies(&format!(
            "    - name: moon-2\n      module:\n        from: {{ url: \"https://m.example/b.wasm\" }}\n        digest: \"{digest}\"\n        implements: {implements}\n        params: {{ period_days: number }}\n      with: {with}\n"
        ))
    };
    let good = format!("sha256:{}", "a".repeat(64));
    from_yaml(&brought(&good, "body", "{ period_days: 9.2 }")).unwrap();

    let e = yaml(&brought("sha256:abc", "body", "{}"));
    assert_eq!(e.path.pointer(), "/sky/bodies/0/module/digest");
    assert!(matches!(e.kind, ErrorKind::BadDigest { .. }), "{e}");

    let e = yaml(&brought(&good, "medium", "{}"));
    assert_eq!(e.path.pointer(), "/sky/bodies/0/module/implements");
    assert_eq!(
        e.kind,
        ErrorKind::WrongInterface {
            expected: "body",
            found: "medium".into()
        }
    );

    let e = yaml(&brought(&good, "body", "{ period: 9.2 }"));
    assert_eq!(e.path.pointer(), "/sky/bodies/0/with/period");
    assert_eq!(
        e.kind,
        ErrorKind::UnknownParameter {
            name: "period".into()
        }
    );

    let e = yaml(&brought(&good, "body", "{ period_days: nine }"));
    assert_eq!(e.path.pointer(), "/sky/bodies/0/with/period_days");
    assert_eq!(
        e.kind,
        ErrorKind::ParameterType {
            name: "period_days".into(),
            expected: "a number"
        }
    );

    let e = yaml(&bodies("    - { name: m, use: my-moon }\n"));
    assert_eq!(e.path.pointer(), "/sky/bodies/0/use");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
}

/// The calibrated defaults' own numbers are not in this version: refused by
/// capability, whatever they hold.
#[test]
fn the_physical_numbers_are_not_in_this_version() {
    for body in [
        "  physical:\n    schema: tuile-air-defaults/1\n",
        "  physical:\n    medium: { aerosol: { aod_550: 0.06 } }\n",
        "  physical: 1\n",
    ] {
        let e = yaml(&format!("scene: 0\natmosphere:\n{body}"));
        assert_eq!(e.path.pointer(), "/atmosphere/physical", "{body}");
        assert!(
            matches!(e.kind, ErrorKind::NotInThisVersion { .. }),
            "{body}: {e}"
        );
        assert_eq!(e.kind.code(), "not-in-this-version");
    }
}

#[test]
fn atmospheres_this_model_cannot_name() {
    let e = yaml("scene: 0\natmosphere:\n  use: \"a b\"\n");
    assert_eq!(e.path.pointer(), "/atmosphere/use");
    assert!(matches!(e.kind, ErrorKind::UnknownPreset { .. }), "{e}");
    let e = yaml("scene: 0\natmosphere:\n  preset: clear\n");
    assert_eq!(e.path.pointer(), "/atmosphere/preset");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
}

/// A refusal reads as its path and its reason.
#[test]
fn a_refusal_names_its_node_in_its_message() {
    let e = yaml("scene: 0\nlook:\n  contrast: 9\n");
    assert_eq!(
        e.to_string(),
        "/look/contrast: 9 is outside [0.25, 4] (TUILE_LOOK_CONTRAST)"
    );
}

/// `scene: 0`, then `body`.
fn scene(body: &str) -> SceneError {
    yaml(&format!("scene: 0\n{body}"))
}

const POSE: &str = "camera:\n  pose:\n    eye: { lon: 2, lat: 46, height_m: 2000 }\n";

#[test]
fn a_camera_is_one_pose_in_this_version() {
    let e = scene("camera: {}\n");
    assert_eq!(e.path.pointer(), "/camera");
    assert_eq!(e.kind, ErrorKind::Missing { field: "pose" });
    for later in ["follow", "look_at", "keys", "then", "hand", "clear"] {
        let e = scene(&format!("camera:\n  {later}: {{}}\n"));
        assert_eq!(e.path.pointer(), format!("/camera/{later}"));
        assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    }
    let e = scene(&format!(
        "{POSE}    heading_deg: 0\n    pitch_deg: 0\n    roll_deg: 5\n"
    ));
    assert_eq!(e.path.pointer(), "/camera/pose/roll_deg");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    let e = scene(&format!("{POSE}    heading_deg: 0\n"));
    assert_eq!(e.kind, ErrorKind::Missing { field: "pitch_deg" });
}

#[test]
fn a_pose_out_of_its_ranges() {
    for (body, at) in [
        (
            "    heading_deg: 0\n    pitch_deg: 91\n",
            "/camera/pose/pitch_deg",
        ),
        (
            "    heading_deg: 0\n    pitch_deg: -90.5\n",
            "/camera/pose/pitch_deg",
        ),
        (
            "    heading_deg: 361\n    pitch_deg: 0\n",
            "/camera/pose/heading_deg",
        ),
    ] {
        let e = scene(&format!("{POSE}{body}"));
        assert_eq!(e.path.pointer(), at);
        assert!(matches!(e.kind, ErrorKind::OutOfRange { .. }), "{e}");
    }
    let e = scene("camera:\n  pose:\n    eye: { lon: 181, lat: 0, height_m: 0 }\n");
    assert_eq!(e.path.pointer(), "/camera/pose/eye/lon");
    assert!(matches!(e.kind, ErrorKind::OutOfRange { .. }), "{e}");
    let e = scene("camera:\n  pose:\n    eye: { lon: 0, lat: -91, height_m: 0 }\n");
    assert_eq!(e.path.pointer(), "/camera/pose/eye/lat");
    let e = scene("camera:\n  pose:\n    eye: { lon: 0, lat: 0, above_ground_m: 50 }\n");
    assert_eq!(e.path.pointer(), "/camera/pose/eye/above_ground_m");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
}

#[test]
fn a_pace_is_a_constant_that_never_runs_backwards() {
    let e = scene("time:\n  pace: -1\n");
    assert_eq!(e.path.pointer(), "/time/pace");
    assert!(matches!(e.kind, ErrorKind::OutOfRange { .. }), "{e}");
    let e = scene("time:\n  pace: { keys: [[0, 1], [10, 60]] }\n");
    assert_eq!(e.path.pointer(), "/time/pace");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
}

#[test]
fn a_credential_never_rides_in_an_address() {
    for address in [
        "https://tiles.example/{z}/{x}/{y}.png?key=abc",
        "https://tiles.example/{z}/{x}/{y}.png?v=2&Access_Token=abc",
        "https://user:pass@tiles.example/{z}/{x}/{y}.png",
    ] {
        let e = scene(&format!(
            "layers:\n  - {{ name: a, kind: imagery, from: {{ tiles: {{ template: \"{address}\" }} }} }}\n"
        ));
        assert_eq!(e.path.pointer(), "/layers/0/from/tiles/template");
        assert!(
            matches!(e.kind, ErrorKind::CredentialInAddress { .. }),
            "{e}"
        );
        assert_eq!(e.kind.code(), "credential-in-address");
    }
    let e = scene("ground:\n  from: { url: \"https://t.example/layer.json?token=x\" }\n");
    assert_eq!(e.path.pointer(), "/ground/from/url");
    assert!(
        matches!(e.kind, ErrorKind::CredentialInAddress { .. }),
        "{e}"
    );
    let e = scene("ground:\n  from: { catalogue: a }\n  credential: \"not a name\"\n");
    assert_eq!(e.path.pointer(), "/ground/credential");
    assert!(matches!(e.kind, ErrorKind::BadIdentifier { .. }), "{e}");
}

#[test]
fn a_source_has_one_provider_that_gives_what_its_place_reads() {
    let e = scene("ground:\n  from: { url: \"https://t.example/layer.json\", catalogue: a }\n");
    assert_eq!(e.path.pointer(), "/ground/from");
    assert_eq!(e.kind, ErrorKind::OneProvider { count: 2 });
    let e = scene("ground:\n  from: {}\n");
    assert_eq!(e.kind, ErrorKind::OneProvider { count: 0 });
    let e =
        scene("ground:\n  from: { tiles: { template: \"https://t.example/{z}/{x}/{y}.png\" } }\n");
    assert_eq!(e.path.pointer(), "/ground/from/tiles");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    let e = scene("layers:\n  - { name: a, kind: imagery, from: { url: \"https://t.example/tiles.json\" } }\n");
    assert_eq!(e.path.pointer(), "/layers/0/from/url");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    let e = scene("ground:\n  from: { archive: {} }\n");
    assert_eq!(e.path.pointer(), "/ground/from/archive");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    let e = scene("ground:\n  from: { catalogue: Example.Terrain }\n");
    assert_eq!(e.path.pointer(), "/ground/from/catalogue");
    assert!(matches!(e.kind, ErrorKind::BadIdentifier { .. }), "{e}");
    let e = scene("ground:\n  from: { url: \"ftp://t.example/layer.json\" }\n");
    assert!(matches!(e.kind, ErrorKind::BadAddress { .. }), "{e}");
}

#[test]
fn a_template_and_its_levels() {
    let layer = |tiles: &str| {
        scene(&format!(
            "layers:\n  - {{ name: a, kind: imagery, from: {{ tiles: {tiles} }} }}\n"
        ))
    };
    let e = layer("{ template: \"https://t.example/{z}/{x}.png\" }");
    assert_eq!(e.path.pointer(), "/layers/0/from/tiles/template");
    assert!(matches!(e.kind, ErrorKind::BadAddress { .. }), "{e}");
    let e = layer("{ template: \"https://t.example/{z}/{x}/{y}.png\", levels: [12, 3] }");
    assert_eq!(e.path.pointer(), "/layers/0/from/tiles/levels/1");
    assert!(matches!(e.kind, ErrorKind::OutOfRange { .. }), "{e}");
    let e = layer("{ template: \"https://t.example/{z}/{x}/{y}.png\", levels: [0, 31] }");
    assert_eq!(e.path.pointer(), "/layers/0/from/tiles/levels/1");
    let e = layer("{ template: \"https://t.example/{z}/{x}/{y}.png\", levels: [0, 2.5] }");
    assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
    let e = layer("{ template: \"https://t.example/{z}/{x}/{y}.png\", scheme: mercator }");
    assert!(matches!(e.kind, ErrorKind::UnknownWord { .. }), "{e}");
}

#[test]
fn layers_are_named_once_and_of_a_kind_this_version_reads() {
    let e = scene(
        "layers:\n  - { name: a, kind: imagery, from: { catalogue: x } }\n  - { name: a, kind: imagery, from: { catalogue: y } }\n",
    );
    assert_eq!(e.path.pointer(), "/layers/1/name");
    assert!(matches!(e.kind, ErrorKind::DuplicateName { .. }), "{e}");
    let e = scene("layers:\n  - { name: glider, kind: model, from: { catalogue: x } }\n");
    assert_eq!(e.path.pointer(), "/layers/0/kind");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    let e = scene("layers:\n  - { name: a, kind: picture-frame, from: { catalogue: x } }\n");
    assert!(matches!(e.kind, ErrorKind::UnknownWord { .. }), "{e}");
    let e =
        scene("layers:\n  - { name: a, kind: imagery, from: { catalogue: x }, opacity: 0.5 }\n");
    assert_eq!(e.path.pointer(), "/layers/0/opacity");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    let e = scene("layers: {}\n");
    assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
    let e = scene("layers:\n  - { name: \"a b\", kind: imagery, from: { catalogue: x } }\n");
    assert!(matches!(e.kind, ErrorKind::BadIdentifier { .. }), "{e}");
}

#[test]
fn a_tileset_layer_and_what_it_takes() {
    let tileset = |rest: &str| {
        scene(&format!(
            "layers:\n  - {{ name: city, kind: tileset, {rest} }}\n"
        ))
    };
    let e = tileset("from: { tiles: { template: \"https://t.example/{z}/{x}/{y}.png\" } }");
    assert_eq!(e.path.pointer(), "/layers/0/from/tiles");
    assert_eq!(e.kind.code(), "not-for-this-kind");
    let e = tileset("from: { catalogue: city }, detail: 0");
    assert_eq!(e.path.pointer(), "/layers/0/detail");
    assert!(matches!(e.kind, ErrorKind::OutOfRange { .. }), "{e}");
    let e = tileset("from: { catalogue: city }, visible: \"yes\"");
    assert_eq!(e.path.pointer(), "/layers/0/visible");
    assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
    let e = tileset("from: { url: \"https://t.example/city/tileset.json?access_token=x\" }");
    assert_eq!(e.path.pointer(), "/layers/0/from/url");
    assert!(
        matches!(e.kind, ErrorKind::CredentialInAddress { .. }),
        "{e}"
    );
    let imagery = |rest: &str| {
        scene(&format!(
            "layers:\n  - {{ name: a, kind: imagery, from: {{ catalogue: x }}, {rest} }}\n"
        ))
    };
    let e = imagery("detail: 2");
    assert_eq!(e.path.pointer(), "/layers/0/detail");
    assert_eq!(e.kind.code(), "not-for-this-kind");
    let e = imagery("visible: false");
    assert!(matches!(e.kind, ErrorKind::NotInThisVersion { .. }), "{e}");
    let e = imagery("ground: kept");
    assert_eq!(e.path.pointer(), "/layers/0/ground");
    assert_eq!(e.kind.code(), "not-for-this-kind");
}

#[test]
fn a_tilesets_ground_is_replaced_or_kept() {
    let tileset = |rest: &str| {
        scene(&format!(
            "layers:\n  - {{ name: trees, kind: tileset, from: {{ catalogue: trees }}, {rest} }}\n"
        ))
    };
    for word in ["covered", "Kept", "standing"] {
        let e = tileset(&format!("ground: {word}"));
        assert_eq!(e.path.pointer(), "/layers/0/ground", "{word}");
        assert!(
            matches!(e.kind, ErrorKind::UnknownWord { .. }),
            "{word}: {e}"
        );
    }
    for form in ["true", "[kept]", "2"] {
        let e = tileset(&format!("ground: {form}"));
        assert_eq!(e.path.pointer(), "/layers/0/ground", "{form}: {e}");
    }
    let e = scene(
        "layers:\n  - { name: a, kind: tileset, from: { catalogue: a } }\n  \
         - { name: b, kind: imagery, from: { catalogue: b }, ground: replaced }\n",
    );
    assert_eq!(e.path.pointer(), "/layers/1/ground");
    assert_eq!(e.kind.code(), "not-for-this-kind");
}

#[test]
fn an_asset_service_is_named_and_its_asset_numbered() {
    let ground = |from: &str| scene(&format!("ground:\n  from: {{ asset-service: {from} }}\n"));
    let e = ground("{ service: main, asset: 0 }");
    assert_eq!(e.path.pointer(), "/ground/from/asset-service/asset");
    assert!(matches!(e.kind, ErrorKind::OutOfRange { .. }), "{e}");
    let e = ground("{ service: main, asset: 1.5 }");
    assert!(matches!(e.kind, ErrorKind::WrongType { .. }), "{e}");
    let e = ground("{ service: main, asset: 9007199254740992 }");
    assert!(matches!(e.kind, ErrorKind::OutOfRange { .. }), "{e}");
    let e = ground("{ service: \"https://assets.example\", asset: 1 }");
    assert_eq!(e.path.pointer(), "/ground/from/asset-service/service");
    assert!(matches!(e.kind, ErrorKind::BadIdentifier { .. }), "{e}");
    let e = ground("{ service: main }");
    assert_eq!(e.kind, ErrorKind::Missing { field: "asset" });
    let e = ground("{ service: main, asset: 1, token: x }");
    assert!(matches!(e.kind, ErrorKind::UnknownField { .. }), "{e}");
}
