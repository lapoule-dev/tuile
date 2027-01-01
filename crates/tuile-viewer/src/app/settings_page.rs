// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a phone's settings page and the viewer's menu both switch, kept one.
//!
//! A choice made in the menu is written to the page (`crate::shell`'s
//! `keep_*`), which the next launch reads first. A choice made on the page
//! while the viewer was away is taken up as the viewer comes back: the page
//! is read as it leaves and again as it returns, and only what changed in
//! between is carried out — so a session started by a flag that says
//! otherwise than the page is not turned back by merely leaving it. No page,
//! no change: a desktop, a browser, Android.

use crate::host::{Host, Machine};
use crate::lighting::Lighting;
use crate::sea::Sea;
use crate::steer::Command;
use crate::survey_terrain::SurveyTerrain;

/// The page's switches, as last read; `None` for one never touched.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Page {
    lighting: Option<Lighting>,
    compression: Option<tuile_wgpu::ImageryCompression>,
    /// The procedural sea, on or off: the page has no word on its state.
    sea: Option<bool>,
    /// The survey terrain (the national LiDAR models): on is every survey
    /// of the catalogue that covers, off is none — a phone's page is one
    /// switch, and the LiDAR menu is where they are chosen one at a time.
    survey_terrain: Option<bool>,
    /// The camera's lens, as the page keeps it (`crate::lens`): a focal
    /// length, which is the field of view in other units.
    lens: Option<crate::lens::Lens>,
}

impl Page {
    pub(super) fn read() -> Self {
        Self::of(&Machine)
    }

    fn of(host: &dyn Host) -> Self {
        let said = |key| host.setting(key).filter(|v| !v.trim().is_empty());
        Self {
            lighting: said(crate::host::LIGHTING_KEY).and_then(|v| Lighting::named(&v).ok()),
            compression: said(crate::host::IMAGERY_COMPRESSION_KEY)
                .and_then(|v| tuile_wgpu::compression_named(&v).ok()),
            sea: said(crate::host::SEA_KEY)
                .and_then(|v| Sea::named(&v).ok())
                .map(Sea::is_on),
            survey_terrain: said(crate::host::SURVEY_TERRAIN_KEY)
                .and_then(|v| SurveyTerrain::named(&v).ok())
                .map(|chosen| chosen.is_on()),
            lens: said(crate::host::LENS_KEY).and_then(|v| crate::lens::Lens::named(&v).ok()),
        }
    }

    /// What the person changed on the page since it read `before`, in a
    /// session whose sea is `sea`.
    fn changes(&self, before: &Self, sea: Sea) -> Vec<Command> {
        let lighting = self
            .lighting
            .filter(|_| self.lighting != before.lighting)
            .map(Command::Lighting);
        let compression = self
            .compression
            .filter(|_| self.compression != before.compression)
            .map(Command::Compression);
        let sea = self
            .sea
            .filter(|_| self.sea != before.sea)
            .map(|on| Command::Sea(sea.turned(on)));
        // Switched on the page, the survey terrain is kept and taken on the
        // session that comes back to the front: the globe is composed again
        // around it (`crate::survey_terrain`).
        let survey_terrain = self
            .survey_terrain
            .filter(|_| self.survey_terrain != before.survey_terrain)
            .map(|on| {
                Command::Surveys(if on {
                    crate::steer::SurveyAsk::Automatic
                } else {
                    crate::steer::SurveyAsk::Off
                })
            });
        // The lens takes hold at once, unlike the survey terrain: a focal
        // length is the field of view, and nothing was composed with it.
        let lens = self
            .lens
            .filter(|_| self.lens != before.lens)
            .map(Command::Lens);
        lighting
            .into_iter()
            .chain(compression)
            .chain(sea)
            .chain(survey_terrain)
            .chain(lens)
            .collect()
    }
}

impl super::App {
    /// Carries out what was changed on the settings page while the viewer
    /// was away.
    pub(super) fn follow_the_settings_page(&mut self) {
        let now = Page::read();
        let before = std::mem::replace(&mut self.page, now);
        for command in now.changes(&before, self.views.sea) {
            self.apply(command);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A phone whose settings page holds these.
    struct Phone(HashMap<&'static str, &'static str>);

    impl Host for Phone {
        fn var(&self, _name: &str) -> Option<String> {
            None
        }
        fn read(&self, _path: &std::path::Path) -> std::io::Result<String> {
            Err(std::io::ErrorKind::NotFound.into())
        }
        fn is_macos(&self) -> bool {
            true
        }
        fn setting(&self, key: &str) -> Option<String> {
            self.0.get(key).map(|v| (*v).to_owned())
        }
    }

    fn page(values: &[(&'static str, &'static str)]) -> Page {
        Page::of(&Phone(values.iter().copied().collect()))
    }

    /// **What changed on the page while away is carried out, and nothing
    /// else**: an untouched page, or one that already disagreed with the
    /// session, asks for nothing.
    #[test]
    fn only_what_changed_on_the_page_is_carried_out() {
        let dark = page(&[("lighting", "0"), ("imagery_compression", "off")]);
        let lit = page(&[("lighting", "1"), ("imagery_compression", "off")]);
        let both = page(&[("lighting", "1"), ("imagery_compression", "auto")]);
        let untouched = page(&[]);
        assert_eq!(dark.changes(&dark, Sea::default()), []);
        assert_eq!(untouched.changes(&dark, Sea::default()), []);
        assert_eq!(
            lit.changes(&dark, Sea::default()),
            [Command::Lighting(Lighting::On)]
        );
        assert_eq!(
            dark.changes(&lit, Sea::default()),
            [Command::Lighting(Lighting::Off)]
        );
        assert_eq!(
            lit.changes(&untouched, Sea::default()).len(),
            2,
            "touched for the first time"
        );
        let auto = Command::Compression(tuile_wgpu::ImageryCompression::Auto);
        assert_eq!(both.changes(&lit, Sea::default()), [auto]);
        assert_eq!(page(&[("lighting", "dim")]), untouched, "unreadable");
    }

    /// **The survey terrain switched on the page is carried out**, and an
    /// untouched page asks for nothing: the national LiDAR models are off
    /// until a person turns them on, and nothing of them is asked for
    /// while they are (`crate::survey_terrain`).
    #[test]
    fn the_survey_terrains_switch_is_carried_out() {
        let (off, on) = (
            page(&[("survey_terrain", "0")]),
            page(&[("survey_terrain", "1")]),
        );
        assert_eq!(
            on.changes(&off, Sea::default()),
            [Command::Surveys(crate::steer::SurveyAsk::Automatic)]
        );
        assert_eq!(
            off.changes(&on, Sea::default()),
            [Command::Surveys(crate::steer::SurveyAsk::Off)]
        );
        assert_eq!(on.changes(&on, Sea::default()), []);
        assert_eq!(page(&[]).changes(&on, Sea::default()), []);
    }

    /// The sea switched on the page is switched in the session, and so in
    /// the menu, which marks the session's; its state stays as chosen.
    #[test]
    fn the_seas_switch_turns_the_session_s_sea() {
        let (off, on) = (
            page(&[("procedural_sea", "0")]),
            page(&[("procedural_sea", "1")]),
        );
        let rough = Sea {
            swell: 3.0,
            ..Sea::default()
        };
        assert_eq!(on.changes(&off, rough), [Command::Sea(rough.turned(true))]);
        assert_eq!(on.changes(&on, rough), []);
        let running = rough.turned(true);
        assert_eq!(off.changes(&on, running), [Command::Sea(rough)]);
    }
}
