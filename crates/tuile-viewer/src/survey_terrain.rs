// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Whether the survey terrains a catalogue names are laid over the globe:
//! the viewer's setting, **off by default**.
//!
//! The sources the viewer ships with (`crate::built_in_sources`) name two
//! dozen national survey terrains — the LiDAR-derived models published at a
//! metre a sample or less, each read one box at a time from a map or a
//! coverage service of its own (`tuile_terrain::survey`). They are the
//! finest relief there is, and they cost the most to ask for: a service of
//! that kind answers one request per terrain tile, and several answer only
//! so many at once before they refuse.
//!
//! So they are asked for only when a person asks for them. Off — the
//! setting as it comes — **the scene is composed without them entirely**:
//! `crate::catalogue::surveys` names none, so `crate::globe::surveyed`
//! resolves none (no capabilities, no footprint, no grid), lays none, and
//! composes the world's own `layer.json`. The quadtree is deepened nowhere,
//! no survey tile is ever selected, nothing of a survey enters the graphics
//! budget, and no request is ever sent. On, every survey the catalogue
//! names that can be drawn is laid over the relief where it reaches.
//!
//! Every viewer reads the setting the same way, as `crate::lighting` and
//! `crate::sea` are read: what the person last chose — the menu's *Survey
//! Terrain (LiDAR)* item, kept by the shell between sessions, and on a phone
//! the switch of its settings page — else off. The choice is read when the
//! globe is composed, so it is the next session that is composed with the
//! surveys; the menu says so when it is switched.
//!
//! A host that hands the viewer surveys of its own (`ViewerHost::surveys`)
//! has named them itself, and this setting does not take them away.

/// Whether a catalogue's survey terrains are laid over the globe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SurveyTerrain {
    #[default]
    Off,
    On,
}

impl SurveyTerrain {
    pub(crate) const ON: &'static str = "on";
    pub(crate) const OFF: &'static str = "off";

    /// `on` or `off` — and `1`/`0`, `true`/`false`, `yes`/`no`, a phone's
    /// settings switch keeping a boolean. Anything else is the sentence that
    /// says what it takes.
    pub(crate) fn named(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "on" | "1" | "true" | "yes" => Ok(Self::On),
            "off" | "0" | "false" | "no" => Ok(Self::Off),
            other => Err(format!("the survey terrain is on or off, not {other:?}")),
        }
    }

    /// What [`Self::named`] reads back.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::On => Self::ON,
            Self::Off => Self::OFF,
        }
    }

    pub(crate) fn is_on(self) -> bool {
        self == Self::On
    }

    /// What a switch turns.
    pub(crate) fn turned(on: bool) -> Self {
        if on {
            Self::On
        } else {
            Self::Off
        }
    }
}

/// The setting a session opens with: what was said for it, else what the
/// person last chose (`kept`), else off.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn chosen(
    said: Option<SurveyTerrain>,
    kept: impl FnOnce() -> Option<SurveyTerrain>,
) -> SurveyTerrain {
    said.or_else(kept).unwrap_or_default()
}

/// What the menu says when the surveys are switched: the globe in front of
/// the person was composed without them, and the next one is composed with
/// them.
pub(crate) const TAKES_EFFECT_NEXT_SESSION: &str =
    "survey terrain (LiDAR) is drawn from the next time this viewer opens";

#[cfg(test)]
mod tests {
    use super::*;

    /// **Off unless a person asks**: the viewers' default.
    #[test]
    fn the_default_is_off() {
        assert_eq!(SurveyTerrain::default(), SurveyTerrain::Off);
        assert!(!SurveyTerrain::default().is_on());
        assert_eq!(chosen(None, || None), SurveyTerrain::Off);
    }

    /// What was said wins over the kept choice, the kept choice over the
    /// default.
    #[test]
    fn said_then_kept_then_off() {
        assert_eq!(
            chosen(None, || Some(SurveyTerrain::Automatic)),
            SurveyTerrain::Automatic
        );
        assert_eq!(
            chosen(Some(SurveyTerrain::Off), || Some(SurveyTerrain::Automatic)),
            SurveyTerrain::Off
        );
    }

    /// Every choice is read back as it was written, and anything else is a
    /// sentence that says what it takes.
    #[test]
    fn a_choice_is_read_as_it_is_written() {
        for (text, name) in [
            ("off", "off"),
            (" OFF ", "off"),
            ("0", "off"),
            ("automatic", "automatic"),
            ("on", "automatic"),
            ("all", "automatic"),
            ("fr.ign.lidar-hd", "fr.ign.lidar-hd"),
            ("fr.ign.lidar-hd, de.by.dgm1", "fr.ign.lidar-hd,de.by.dgm1"),
        ] {
            let choice = SurveyTerrain::named(text).expect(text);
            assert_eq!(choice.name(), name, "{text:?}");
            assert_eq!(SurveyTerrain::named(&choice.name()), Ok(choice), "{text:?}");
        }
        for wrong in ["", "   ", ",", "the french one", "a,b c"] {
            assert!(SurveyTerrain::named(wrong).is_err(), "{wrong:?}");
        }
    }

    /// Automatic takes every survey the catalogue lists; a chosen set takes
    /// its own and no other.
    #[test]
    fn automatic_takes_them_all_and_a_chosen_set_takes_its_own() {
        assert!(SurveyTerrain::Automatic.includes("anything.at.all"));
        let one = SurveyTerrain::Chosen(vec!["de.by.dgm1".to_owned()]);
        assert!(one.includes("de.by.dgm1"));
        assert!(!one.includes("fr.ign.lidar-hd"));
    }

    /// **Switching one survey names a set**: from off it is that one alone,
    /// from automatic it is every other, and the last one switched off is
    /// off again — a session with nothing chosen asks nothing.
    #[test]
    fn switching_one_survey_names_the_set() {
        let listed = listed();
        let one = SurveyTerrain::Off.with("de.by.dgm1", true, &listed);
        assert_eq!(one, SurveyTerrain::Chosen(vec!["de.by.dgm1".to_owned()]));
        assert_eq!(one.with("de.by.dgm1", false, &listed), SurveyTerrain::Off);
        let all_but = SurveyTerrain::Automatic.with("ch.swisstopo.alti", false, &listed);
        assert_eq!(
            all_but,
            SurveyTerrain::Chosen(vec!["fr.ign.lidar-hd".to_owned(), "de.by.dgm1".to_owned()])
        );
        // Added back in the catalogue's order, not the order the switches
        // were flicked in.
        assert_eq!(
            all_but.with("ch.swisstopo.alti", true, &listed),
            SurveyTerrain::Chosen(listed.clone())
        );
        // Switching on one already on changes nothing.
        assert_eq!(one.with("de.by.dgm1", true, &listed), one);
    }
}
