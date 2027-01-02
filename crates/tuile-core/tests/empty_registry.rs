// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A 3D Tiles session cannot be opened over an empty registry.** Refused
//! before a single request is spent: a session that fetches every tile and
//! decodes none is one nobody meant to ask for.

use tuile_core::content::Codecs;

#[test]
fn a_session_over_an_empty_registry_is_refused() {
    let tileset = tuile_core::Tileset::from_json_bytes(
        br#"{ "asset": { "version": "1.1" }, "geometricError": 8,
              "root": { "boundingVolume": { "sphere": [0,0,0,1] },
                        "geometricError": 0, "content": { "uri": "a.bin" } } }"#,
        &url::Url::parse("file:///t/tileset.json").expect("url"),
    )
    .expect("a tileset");
    let opened = tuile_core::runtime::in_process(
        tileset,
        std::sync::Arc::new(tuile_core::fetch::FsFetcher),
        Codecs::new(),
        tuile_core::Config::default(),
        tuile_core::budget::BudgetConfig::batch(),
    );
    match opened {
        Err(tuile_core::runtime::SessionError::NoCodecs) => {}
        Ok(_) => panic!("a session with no codec was opened"),
        Err(e) => panic!("refused for the wrong reason: {e}"),
    }
}
