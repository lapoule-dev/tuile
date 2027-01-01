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
//! # How a switch takes hold, at once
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
//!   out of *that* tree — so a survey switched off in the tree it was
//!   switched on in would go on being selected, found absent, and answered by
//!   the world's relief: exactly the work this setting exists to avoid.
//! - How deep the tree may divide at all is settled once, from the merged
//!   `layer.json`, when `tuile_planetary::globe_on` builds it.
//!
//! So the switch does not bend the globe that is standing: it **composes
//! another one**, with a tree, a loader and heights of its own, and the two
//! stand in the same scene for as long as the swap takes
//! (`crate::app::surveys`, `crate::shell::Started::compose_globe_again`). A
//! scene takes sources under tags of its own (`tuile_core::Composite`), and
//! the globe is one of them — so a second globe is one more source, joined
//! while the first keeps drawing.
//!
//! Two globes of the same world, both drawn, would be two coplanar surfaces
//! fighting for the same pixels. They never are: the new one joins the scene
//! **hidden** (`ContentPump::hide_source`) and loads behind the picture, and
//! the one frame in which it is shown is the frame in which the old one is
//! hidden and leaves the scene — new first, old after, as the order for
//! swapping a surface requires. Until that frame the person is looking at the
//! globe they were already looking at; at no point is there neither.
//!
//! When that frame comes is settled by the floor the session pins, which is
//! what every fallback lands on: the new globe takes over once it holds as
//! much of that floor as the globe it replaces — at worst coarse ground,
//! which is always better than no ground — and never while it holds none of
//! it, whatever the clock says. Past a bounded patience it takes over on
//! less, because a survey switched off must stop being asked for. The tiles
//! come from the store rather than the network wherever the relief did not
//! change, which is everywhere a survey does not reach.
//!
//! A host that hands the viewer surveys of its own (`ViewerHost::surveys`)
//! has named them itself, and this setting does not take them away: only
//! what `ViewerHost::lay_surveys` is told changes.

/// Which of the catalogue's survey terrains a session lays. See the module.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SurveyTerrain {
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
    pub const OFF: &'static str = "off";
    pub const AUTOMATIC: &'static str = "automatic";

    /// `off` or `automatic` — and `0`/`1`, `false`/`true`, `no`/`yes`, a
    /// phone's settings switch keeping a boolean, where on means
    /// `automatic` — else the catalogue ids of the surveys to lay, separated
    /// by commas. Anything else is the sentence that says what it takes.
    pub fn named(text: &str) -> Result<Self, String> {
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
    pub fn name(&self) -> String {
        match self {
            Self::Off => Self::OFF.to_owned(),
            Self::Automatic => Self::AUTOMATIC.to_owned(),
            Self::Chosen(ids) => ids.join(","),
        }
    }

    /// Whether any survey at all is laid.
    pub fn is_on(&self) -> bool {
        *self != Self::Off
    }

    /// Whether the survey of this catalogue id is laid, of those the
    /// catalogue lists and that can be drawn.
    pub fn includes(&self, id: &str) -> bool {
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

/// How long a globe composed again is given to hold the floor before it is
/// shown anyway, holding less of it than the globe it replaces.
///
/// Not a deadline for the swap: a globe that holds **none** of the floor
/// never takes over, whatever the clock says (see [`takes_over`]). It is the
/// bound on how long a survey switched off may go on being asked for, which
/// is the guarantee the switch exists to give.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const PATIENCE: std::time::Duration = std::time::Duration::from_secs(20);

/// Whether the globe composed again takes the place of the one on screen,
/// from what each holds of the pinned floor and how long the swap has been
/// waiting.
///
/// The rule is the one that governs every surface swap here: **never a frame
/// with no ground**. So the new globe takes over when it holds as much of the
/// floor as the old one — every place the old one could draw, the new one can
/// draw too, if only coarsely — and, past [`PATIENCE`], when it holds any of
/// it at all rather than let a survey switched off go on being fetched. With
/// nothing held it does not take over, however long it has been: an empty
/// globe shown is a black globe.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn takes_over(new_holds: usize, old_holds: usize, waited: std::time::Duration) -> bool {
    if new_holds == 0 {
        return false;
    }
    new_holds >= old_holds || waited >= PATIENCE
}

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

    /// **A globe with no floor never takes the screen**, however long the
    /// swap has waited: that frame would be the black ground the whole
    /// design exists to prevent. One that holds as much of the floor as the
    /// globe it replaces takes over at once; one that holds less takes over
    /// when the patience is spent, because a survey switched off must stop
    /// being asked for.
    #[test]
    fn a_globe_with_no_floor_never_takes_the_screen() {
        let late = PATIENCE + std::time::Duration::from_secs(1);
        let soon = std::time::Duration::from_millis(50);
        assert!(!takes_over(0, 12, soon));
        assert!(!takes_over(0, 12, late), "nothing held is nothing to draw");
        assert!(!takes_over(0, 0, late), "nor when neither holds anything");
        assert!(takes_over(12, 12, soon), "as much floor: at once");
        assert!(takes_over(13, 12, soon));
        assert!(!takes_over(4, 12, soon), "less floor: not yet");
        assert!(
            takes_over(4, 12, late),
            "less floor, but the survey must go"
        );
    }
}
