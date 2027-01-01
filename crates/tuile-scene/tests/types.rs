// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The committed language types are the ones the model derives: a change to
//! the model that is not regenerated fails here. Rewrite them with
//! `TUILE_SCENE_WRITE_TYPES=1 cargo test -p tuile-scene --features types --test types`.

use std::path::PathBuf;

fn held_equal(relative: &str, generated: String) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    if std::env::var_os("TUILE_SCENE_WRITE_TYPES").is_some() {
        std::fs::write(&path, &generated).expect("the generated file is written");
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    if committed != generated {
        // The whole of it, between markers, so that it can be taken from a
        // log as well as written by the variable above.
        println!("----- BEGIN GENERATED {relative} -----\n{generated}----- END GENERATED {relative} -----");
    }
    assert!(
        committed == generated,
        "{relative} is not what the model derives: regenerate it (see this test's header)"
    );
}

#[test]
fn typescript_is_the_models() {
    held_equal("web/types/scene.d.ts", tuile_scene::types::typescript());
}

#[test]
fn generic_types_are_named_by_their_value() {
    let ts = tuile_scene::types::typescript();
    for name in [
        "ExprNumber",
        "ExprAngle",
        "ExprPlace",
        "KeysNumber",
        "KeysAngle",
        "KeysWhen",
        "KeyNumber",
    ] {
        assert!(
            ts.contains(&format!("export type {name} =")),
            "{name} is declared"
        );
    }
    assert!(ts.contains("keys: KeyNumber[];"), "keys are a list of keys");
    assert!(
        ts.contains("| [number, number]\n") && ts.contains("| [number, number, Ease];"),
        "a key is a typed tuple, with or without its ease"
    );
    assert!(!ts.contains("null"), "the language has no null");
}

#[test]
fn python_is_the_models() {
    held_equal(
        "python/python/tuile_scene/types.py",
        tuile_scene::types::python(),
    );
}

#[test]
fn python_names_generic_types_by_their_value() {
    let py = tuile_scene::types::python();
    for name in ["ExprNumber", "ExprAngle", "ExprPlace", "KeyNumber"] {
        assert!(
            py.contains(&format!("{name}: TypeAlias = ")),
            "{name} is declared"
        );
    }
    for name in ["KeysNumber", "KeysAngle", "KeysWhen"] {
        assert!(
            py.contains(&format!("class {name}(TypedDict, closed=True):")),
            "{name} is declared"
        );
    }
    assert!(
        py.contains("KeyNumber: TypeAlias = \"tuple[float, float] | tuple[float, float, Ease]\""),
        "a key is a typed tuple, with or without its ease, quoted as every alias is"
    );
    assert!(!py.contains("None"), "the language has no null");
}
