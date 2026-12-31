// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The viewers' shared menu against the terminal.
//!
//! macOS, a page, the phones and the terminal's options panel read one
//! table. What the panel leaves out is named here ([`NOT_HERE`]), so an
//! entry that disappears from it fails the test, as does one that comes
//! back. The keys that did something before there was a panel still do it
//! ([`KEYS`]).

use crate::input::{Gesture, BINDINGS};
use tuile_viewer::offscreen::{default_menu, shared_menu, ImageryChoice, TilesetChoice};

/// The entries with a key of their own.
const KEYS: &[(&str, Gesture)] = &[
    ("North Up", Gesture::Key('n')),
    ("Next Layer", Gesture::Key('i')),
    (LAYER, Gesture::Layers),
    (TILESET, Gesture::Tilesets),
    ("Save Snapshot", Gesture::Capture),
    ("Procedural Sea", Gesture::Sea),
    ("Budget Window", Gesture::Budget),
    ("Budget Window: Tables", Gesture::Budget),
];

/// The entries that have no sense in a terminal, and why.
const NOT_HERE: &[(&str, &str)] = &[
    (
        "Centre on Current Location",
        "over a remote shell, the machine is not where the person is",
    ),
    ("Budget Window: Cumulative", DRAWN),
    ("Budget Window: Levels With an Issue", DRAWN),
    ("Budget Window: Preload Reservoir", DRAWN),
    ("Budget Window: Sum From Now", DRAWN),
];

const DRAWN: &str = "a view of the drawn budget window; the terminal has the budget as text";

const LAYER: &str = "a layer";
const TILESET: &str = "a tileset";

/// **Every entry of the shared menu is in the options panel, or is named
/// with its reason** — one of the two, and each still in the menu.
#[test]
fn every_shared_entry_is_in_the_panel_or_has_a_reason() {
    let layers = [
        ImageryChoice::new("layer", LAYER, 1, ""),
        ImageryChoice::new("other", LAYER, 2, ""),
    ];
    let tilesets = [TilesetChoice::new(TILESET, 3)];
    let panel: Vec<String> = default_menu(&layers, &tilesets, &[])
        .into_iter()
        .flat_map(|section| section.lines)
        .filter(|line| line.id.is_some())
        .map(|line| line.title)
        .collect();
    let shared: Vec<String> = shared_menu(&layers, &tilesets, &[])
        .into_iter()
        .flat_map(|(_, titles)| titles)
        .collect();
    for entry in &shared {
        let shown = panel.contains(entry);
        let named = NOT_HERE.iter().any(|(title, _)| title == entry);
        assert!(shown != named, "{entry}: shown {shown}, left out {named}");
    }
    for (title, why) in NOT_HERE {
        assert!(shared.iter().any(|entry| entry == title), "{title}");
        assert!(!why.is_empty(), "{title}");
    }
    for (title, gesture) in KEYS {
        assert!(shared.iter().any(|entry| entry == title), "{title}");
        let bound = BINDINGS.iter().any(|binding| binding.gesture == *gesture);
        assert!(bound, "{title}: no key does {gesture:?}");
    }
}
