// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The menu on Android: the activity's button and dialogs
//! (`TuileActivity.menu`), which are sent the lines to show and hold the
//! lines chosen until the loop takes them.
//!
//! The button is a small window of its own over the view, and a dialog takes
//! every touch while it is open: nothing of either reaches the globe.

use super::handheld::{as_text, Shell, Table};
use super::State;
use crate::embed::{ImageryChoice, TilesetChoice};
use crate::native::android;

pub(crate) struct Installed {
    table: Table,
}

impl Installed {
    pub(crate) fn install(
        layers: &'static [ImageryChoice],
        tilesets: &[TilesetChoice],
        surveys: &[crate::embed::SurveyChoice],
    ) -> Option<Self> {
        Some(Self {
            table: Table::new(layers, tilesets, surveys, Shell::HERE),
        })
    }

    /// Carries out what was chosen since the last turn, and makes the menu
    /// say `now`. The activity is sent the lines only when a mark moved.
    pub(crate) fn show(&mut self, now: State) {
        while let Some(id) = android::take_menu_choice() {
            self.table.choose(id);
        }
        if let Some(sections) = self.table.changed(now) {
            android::menu(&as_text(&sections));
        }
    }
}
