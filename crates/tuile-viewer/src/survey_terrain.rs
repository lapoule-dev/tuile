// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Which of a catalogue's survey terrains are laid over the globe: the
//! viewer's LiDAR menu, **off by default**.
//!
//! The sources the viewer ships with (`crate::built_in_sources`) name two
//! dozen national survey terrains — the LiDAR-derived models published at a
//! metre a sample or less, each read one box at a time from a map or a
//! coverage service of its own (`tuile_terrain::survey`). They are the
//! finest relief there is, and they cost the most to ask for: a service of
//! that kind answers one request per terrain tile, and several answer only
//! so many at once before they refuse.
//!
//! So a session lays the ones a person named, and no other:
//!
//! - [`SurveyTerrain::Off`], the setting as it comes: **the scene is
//!   composed without survey terrain entirely**. `crate::catalogue::surveys`
//!   names none, so `crate::globe::surveyed` resolves none (no capabilities,
//!   no footprint, no grid), lays none, builds no `Surveyed`, and composes
//!   the world's own `layer.json`. The quadtree is deepened nowhere, no
//!   survey tile is ever selected, nothing of a survey enters the graphics
//!   budget, and no request is ever sent.
//! - [`SurveyTerrain::Chosen`]: these, by catalogue id, and no other —
//!   what the LiDAR menu's switches make, one a survey, several on at once,
//!   built as the 3D Tiles section is. A chosen set emptied is
//!   [`SurveyTerrain::Off`] again.
//! - [`SurveyTerrain::Automatic`]: every survey the catalogue lists that can
//!   be drawn, each laid where it says it reaches. No menu item makes this —
//!   it is what a configuration, a phone's switch or a steering link asks
//!   for; the menu is switches.
//!
//! Every viewer reads the setting the same way, as `crate::lighting` and
//! `crate::sea` are read: what the person last chose — the LiDAR menu, kept
//! by the shell between sessions, and on a phone the switch of its settings
//! page — else off.
//!
//! # Why a switch takes hold when the viewer next opens
//!
//! Imagery is switched under a running session because the globe is built
//! over a switch (`tuile_planetary::SwitchableImagery`) and a drape is a
//! resource of its own, refreshed per generation. A survey is not a drape:
//! it is part of the terrain, and the terrain decides the **shape of the
//! quadtree**.
//!
//! - The tree refines on one shared `tuile_terrain::Availability`, which
//!   **only grows**: ranges fold in as tiles reveal their descendants and are
//!   never withdrawn. A survey's tiles, once advertised, cannot be taken back
//!   out of the tree — so a survey switched off would go on being selected,
//!   found absent, and answered by the world's relief: exactly the work this
//!   setting exists to avoid.
//! - How deep the tree may divide at all is settled once, from the merged
//!   `layer.json`, when `tuile_planetary::globe_on` builds it.
//!
//! Changing the set therefore means a new tree, a new loader and new
//! heights — recomposing the globe, which is what opening a session does. So
//! a switch here records the choice and says when it takes hold, rather than
//! half-laying a survey into a globe already standing. Making it live asks
//! for a withdrawable availability and a switchable terrain; neither exists
//! yet, and both are their own change.
//!
//! A host that hands the viewer surveys of its own (`ViewerHost::surveys`)
//! has named them itself, and this setting does not take them away.

/// Which of the catalogue's survey terrains a session lays. See the module.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum SurveyTerrain {
    /// None at all: nothing of a survey is resolved, selected or asked for.
    #[default]
    Off,
    /// Every survey the catalogue lists that can be drawn.
    Automatic,
    /// These, by catalogue id, and no other. Never empty: an emptied set is
    /// [`Self::Off`].
    Chosen(Vec<String>),
}

impl SurveyTerrain {
    pub(crate) const OFF: &'static str = "off";
    pub(crate) const AUTOMATIC: &'static str = "automatic";

    /// `off` or `automatic` — and `0`/`1`, `false`/`true`, `no`/`yes`, a
    /// phone's settings switch keeping a boolean, where on means
    /// `automatic` — else the catalogue ids of the surveys to lay, separated
    /// by commas. Anything else is the sentence that says what it takes.
    pub(crate) fn named(text: &str) -> Result<Self, String> {
        let text = text.trim();
        match text.to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" | "none" => return Ok(Self::Off),
            "automatic" | "auto" | "on" | "1" | "true" | "yes" | "all" => {
                return Ok(Self::Automatic)
            }
            _ => {}
        }
        let ids: Vec<String> = text
            .split(',')
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        // An id is a catalogue id: letters, digits, and the few marks they
        // are built from. Anything with a space in it is a word nobody knows.
        let well_formed = |id: &String| {
            !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
        };
        if ids.is_empty() || !ids.iter().all(well_formed) {
            return Err(format!(
                "the survey terrain is {:?}, {:?}, or the ids of the surveys to lay, not {text:?}",
                Self::OFF,
                Self::AUTOMATIC
            ));
        }
        Ok(Self::Chosen(ids))
    }

    /// What [`Self::named`] reads back.
    pub(crate) fn name(&self) -> String {
        match self {
            Self::Off => Self::OFF.to_owned(),
            Self::Automatic => Self::AUTOMATIC.to_owned(),
            Self::Chosen(ids) => ids.join(","),
        }
    }

    /// Whether any survey at all is laid.
    pub(crate) fn is_on(&self) -> bool {
        *self != Self::Off
    }

    /// Whether the survey of this catalogue id is laid, of those the
    /// catalogue lists and that can be drawn.
    pub(crate) fn includes(&self, id: &str) -> bool {
        match self {
            Self::Off => false,
            Self::Automatic => true,
            Self::Chosen(ids) => ids.iter().any(|chosen| chosen == id),
        }
    }

    /// The same choice with the survey `id` switched on or off, among the
    /// surveys the session lists (`listed`, in the catalogue's order).
    ///
    /// Switching one off from [`Self::Automatic`] names every other; the last
    /// one switched off is [`Self::Off`] again, so that a session with
    /// nothing chosen is a session that asks nothing.
    pub(crate) fn with(&self, id: &str, on: bool, listed: &[String]) -> Self {
        let mut ids: Vec<String> = match self {
            Self::Off => Vec::new(),
            Self::Automatic => listed.to_vec(),
            Self::Chosen(ids) => ids.clone(),
        };
        ids.retain(|kept| kept != id);
        if on {
            ids.push(id.to_owned());
            // In the catalogue's order, so the setting reads the same
            // whatever order the switches were flicked in.
            ids.sort_by_key(|id| listed.iter().position(|listed| listed == id));
        }
        if ids.is_empty() {
            Self::Off
        } else {
            Self::Chosen(ids)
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

/// What the viewer says when the surveys are switched: the globe in front of
/// the person was composed without them, and the next one is composed with
/// them. See the module for why.
pub(crate) const TAKES_EFFECT_NEXT_SESSION: &str =
    "survey terrain (LiDAR) is laid from the next time this viewer opens";

#[cfg(test)]
mod tests {
    use super::*;

    fn listed() -> Vec<String> {
        ["fr.ign.lidar-hd", "ch.swisstopo.alti", "de.by.dgm1"]
            .iter()
            .map(|id| (*id).to_owned())
            .collect()
    }

    /// **Off unless a person asks**: the viewers' default, and off asks
    /// nothing of anyone.
    #[test]
    fn the_default_is_off() {
        assert_eq!(SurveyTerrain::default(), SurveyTerrain::Off);
        assert!(!SurveyTerrain::default().is_on());
        assert!(!SurveyTerrain::default().includes("fr.ign.lidar-hd"));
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
