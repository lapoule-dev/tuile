// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the language surfaces call. The TypeScript package (WebAssembly in
//! a browser, a native addon in Node) and the Python package bind this one
//! function, so that each binding is a few lines of glue and none of them
//! decides anything: the reading, the refusal, the canonical form and the
//! digest are the model's.

use crate::document::Document;
use crate::{from_json, from_yaml, host};

/// A document accepted: its canonical form, digest and YAML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// RFC 8785 canonical JSON.
    pub canonical: String,
    /// `sha256:` and the hexadecimal SHA-256 of `canonical`.
    pub digest: String,
    pub yaml: String,
}

/// A document refused, flattened for a binding: the sentence, the node as a
/// JSON Pointer, and the refusal's name ([`crate::ErrorKind::code`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub message: String,
    pub path: String,
    pub code: &'static str,
}

/// Reads one document in `notation` (`"json"` or `"yaml"`), validates it and
/// digests it. A notation that is neither is refused at the root as
/// `unknown-notation`.
pub fn check(text: &str, notation: &str) -> Result<Checked, Refusal> {
    Ok(checked(&read(text, notation)?))
}

/// Reads one document as [`check`] does, and refuses besides what the
/// engine does not draw of its sky, its air and its look
/// ([`crate::host`]): the Moon switched off, the Sun switched off, a white
/// balance other than daylight, an air whose thickness or ground changes
/// with time.
///
/// What a host may or may not follow is the host's: a Sun set by hand, and
/// an air or a grade that changes as the shot goes, are drawn by the engine
/// — a film places the one and follows the other — and a host that cannot
/// refuses them itself ([`crate::host::Sky::no_placed_sun`],
/// [`crate::host::Air::steady_only`]).
/// What every host of the engine
/// refuses, whether it makes a window, a page or a film — so that an
/// author sees it where the scene is written, and not when a render is
/// launched. A host's own refusals are the host's: a film's camera, its
/// one imagery layer, its one tileset.
pub fn drawn(text: &str, notation: &str) -> Result<Checked, Refusal> {
    let document = read(text, notation)?;
    let scene = document.compile();
    host::sky(&scene).map_err(not_drawn)?;
    host::air(&document, &scene).map_err(not_drawn)?;
    Ok(checked(&document))
}

/// One document in `notation`, read and validated by the model.
fn read(text: &str, notation: &str) -> Result<Document, Refusal> {
    let read = match notation {
        "json" => from_json(text),
        "yaml" => from_yaml(text),
        other => {
            return Err(Refusal {
                message: format!("`{other}` is not a notation: \"json\" or \"yaml\""),
                path: String::new(),
                code: "unknown-notation",
            })
        }
    };
    read.map_err(|error| Refusal {
        message: error.to_string(),
        path: error.path.pointer(),
        code: error.kind.code(),
    })
}

/// The canonical form, the digest and the YAML of a document read.
fn checked(document: &Document) -> Checked {
    Checked {
        canonical: document.to_canonical_json(),
        digest: document.digest().to_string(),
        yaml: document.to_yaml(),
    }
}

/// A host's refusal, flattened as a binding takes it. Its sentence starts
/// with the node, as every other refusal's does.
fn not_drawn(refusal: host::Refusal) -> Refusal {
    Refusal {
        message: if refusal.path.is_empty() {
            refusal.why.clone()
        } else {
            format!("{}: {}", refusal.path, refusal.why)
        },
        path: refusal.path,
        code: "not-drawn",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_is_checked_in_either_notation() {
        let json = check(r#"{"scene": 0, "look": {"contrast": 1.5}}"#, "json").unwrap();
        let yaml = check("scene: 0\nlook:\n  contrast: 1.5\n", "yaml").unwrap();
        assert_eq!(json, yaml);
        assert_eq!(json.canonical, r#"{"look":{"contrast":1.5},"scene":0}"#);
    }

    #[test]
    fn a_scene_the_engine_draws_is_checked_like_any_other() {
        let text = "scene: 0\nsky: { sun: real, moon: real, stars: on }\natmosphere: { use: clear, clarity: 0.8 }\n";
        assert_eq!(drawn(text, "yaml").unwrap(), check(text, "yaml").unwrap());
    }

    /// A Sun set by hand is one the engine draws: `drawn` takes it, and a
    /// host that cannot place one refuses it itself.
    #[test]
    fn a_sun_set_by_hand_is_drawn() {
        let text =
            "scene: 0\nsky: { sun: { azimuth_deg: 145, elevation_deg: 22.5 }, stars: off }\n";
        assert_eq!(drawn(text, "yaml").unwrap(), check(text, "yaml").unwrap());
    }

    #[test]
    fn a_sky_the_engine_does_not_draw_is_refused_at_its_node() {
        let refusal = drawn("scene: 0\nsky: { moon: off }\n", "yaml").unwrap_err();
        assert_eq!(refusal.path, "/sky/moon");
        assert_eq!(refusal.code, "not-drawn");
        assert!(refusal.message.starts_with("/sky/moon: "), "{refusal:?}");
        // The language itself takes it: only a host refuses it.
        assert!(check("scene: 0\nsky: { moon: off }\n", "yaml").is_ok());
    }

    /// An air that changes as the shot goes is one the engine draws: a
    /// host follows it frame by frame. A host that draws one air for a
    /// whole shot refuses it itself.
    #[test]
    fn an_air_that_changes_with_time_is_drawn() {
        let text =
            "scene: 0\natmosphere: { use: clear, clarity: { keys: [[0, 0.7], [10, 0.85]] } }\n";
        assert_eq!(drawn(text, "yaml").unwrap(), check(text, "yaml").unwrap());
    }

    /// What no host follows is still refused where it is written.
    #[test]
    fn a_white_balance_no_host_sets_is_refused_at_its_node() {
        let text = "scene: 0\nlook: { white_balance: [1, 0.95, 0.9] }\n";
        let refusal = drawn(text, "yaml").unwrap_err();
        assert_eq!(refusal.path, "/look/white_balance");
        assert_eq!(refusal.code, "not-drawn");
        assert!(check(text, "yaml").is_ok());
    }

    #[test]
    fn a_document_neither_reading_takes_is_refused_the_same_way() {
        let refusal = drawn("scene: 0\nlook:\n  contrast: 9\n", "yaml").unwrap_err();
        assert_eq!(refusal.path, "/look/contrast");
        assert_eq!(refusal.code, "out-of-range");
        assert_eq!(drawn("{}", "toml").unwrap_err().code, "unknown-notation");
    }

    #[test]
    fn a_refusal_is_flattened_with_its_node_and_name() {
        let refusal = check("scene: 0\nlook:\n  contrast: 9\n", "yaml").unwrap_err();
        assert_eq!(refusal.path, "/look/contrast");
        assert_eq!(refusal.code, "out-of-range");
        assert!(refusal.message.starts_with("/look/contrast: "));
        assert_eq!(check("{}", "toml").unwrap_err().code, "unknown-notation");
    }
}
