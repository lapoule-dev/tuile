// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The host's survey terrains — the national LiDAR models a catalogue names
//! — switched on and off, from the LiDAR menu, a steering link or a script.
//!
//! One switch a survey, several on at once, **every one of them off until
//! the person switches it on**: the same shape as the 3D Tiles section
//! (`super::tilesets`), for the same reason — a survey is read one box at a
//! time from a service of its own, which answers one request per terrain
//! tile and refuses a flood.
//!
//! Unlike a tileset, a survey is not switched under the running session.
//! The globe is composed once, when the session opens
//! (`crate::globe::assemble`): which surveys are laid over the relief, and
//! how deep the quadtree divides where they reach, are settled there, and
//! the availability a tree refines on only grows. So a switch here records
//! the choice, keeps it (`crate::shell::keep_survey_terrain`) and says when
//! it takes hold — it never half-lays a survey into a globe already
//! composed, and it never starts asking a service under a running session.
//! `crate::survey_terrain` has the whole of the reasoning.

use crate::embed::SurveyChoice;
use crate::survey_terrain::SurveyTerrain;

use super::App;

/// One of the session's surveys, as the host lists it.
pub(super) struct Slot {
    /// What the menu shows and the setting names.
    pub choice: SurveyChoice,
    /// Whether it is meant to be laid. A survey the person switched on in a
    /// session already open is on here and not yet on the globe.
    pub on: bool,
}

impl Slot {
    /// What the setting names it: its catalogue id.
    fn id(&self) -> &str {
        &self.choice.id
    }

    /// The number its terrain is asked for by.
    fn asset(&self) -> i64 {
        self.choice.terrain.asset
    }
}

/// The session's surveys, in the order the host lists them — which is the
/// order the menu shows, so that a bit of
/// [`crate::menu::State::surveys`] is the item above it.
#[derive(Default)]
pub(super) struct Surveys {
    pub slots: Vec<Slot>,
    /// Whether the choice is kept for the next session.
    pub keeps: bool,
}

impl Surveys {
    /// The surveys `offered`, those `chosen` switched on.
    pub(super) fn new(offered: &[SurveyChoice], chosen: &SurveyTerrain, keeps: bool) -> Self {
        Self {
            slots: offered
                .iter()
                .map(|survey| Slot {
                    on: chosen.includes(&survey.id),
                    choice: survey.clone(),
                })
                .collect(),
            keeps,
        }
    }

    /// Which are on, a bit each by their order.
    pub(super) fn bits(&self) -> u32 {
        self.slots
            .iter()
            .take(32)
            .enumerate()
            .filter(|(_, slot)| slot.on)
            .fold(0, |bits, (index, _)| bits | (1 << index))
    }

    /// Every survey the session lists, by id and in its order: what a chosen
    /// set is written in terms of.
    fn listed(&self) -> Vec<String> {
        self.slots.iter().map(|slot| slot.id().to_owned()).collect()
    }

    /// Every survey the session lists, as the menu shows them: the host's
    /// order, which is the order a bit of `crate::menu::State::surveys`
    /// counts in.
    pub(super) fn offered(&self) -> Vec<SurveyChoice> {
        self.slots.iter().map(|slot| slot.choice.clone()).collect()
    }

    /// The choice as it is kept: the ids switched on, or off where none is.
    pub(super) fn chosen(&self) -> SurveyTerrain {
        let on: Vec<String> = self
            .slots
            .iter()
            .filter(|slot| slot.on)
            .map(|slot| slot.id().to_owned())
            .collect();
        if on.is_empty() {
            SurveyTerrain::Off
        } else {
            SurveyTerrain::Chosen(on)
        }
    }

    /// The same choice with `ask` carried out; `None` where nothing changes
    /// and where the ask names a survey this session does not list.
    fn asked(&self, ask: crate::steer::SurveyAsk) -> Result<SurveyTerrain, String> {
        let now = self.chosen();
        match ask {
            crate::steer::SurveyAsk::Off => Ok(SurveyTerrain::Off),
            crate::steer::SurveyAsk::Automatic => Ok(SurveyTerrain::Automatic),
            crate::steer::SurveyAsk::One { asset, on } => {
                let Some(slot) = self.slots.iter().find(|slot| slot.asset() == asset) else {
                    return Err(format!(
                        "the survey terrain {asset} is not one of this session's"
                    ));
                };
                let id = slot.id().to_owned();
                Ok(now.with(&id, on, &self.listed()))
            }
        }
    }
}

impl App {
    /// The session's surveys, as the menu lists them: for a front end that
    /// draws the menu itself (`crate::offscreen`).
    #[cfg(feature = "offscreen")]
    pub(crate) fn survey_choices(&self) -> Vec<SurveyChoice> {
        self.surveys.offered()
    }

    /// Switches the surveys as `ask` says, for the **next** session, and
    /// says so. See the module.
    pub(super) fn ask_the_surveys(&mut self, ask: crate::steer::SurveyAsk) {
        let chosen = match self.surveys.asked(ask) {
            Ok(chosen) => chosen,
            Err(why) => {
                self.say(&why);
                return;
            }
        };
        let changed = chosen != self.surveys.chosen();
        for slot in &mut self.surveys.slots {
            slot.on = chosen.includes(&slot.choice.id);
        }
        // Kept even when unchanged, as the lighting and the sea are: a link
        // that says what the person already has is still their choice.
        if self.surveys.keeps {
            crate::shell::keep_survey_terrain(&chosen);
        }
        if changed {
            tracing::info!(
                survey_terrain = chosen.name(),
                "survey terrain switched for the next session"
            );
            self.say(crate::survey_terrain::TAKES_EFFECT_NEXT_SESSION);
        }
        self.draw_soon();
    }

    /// Sets how far a tile's ground mesh may depart from the grid its
    /// source samples, for the **next** session, and says so. See
    /// [`crate::ground_mesh`] for why the next.
    pub(super) fn ask_the_ground_mesh(&mut self, simplify: tuile_terrain::Simplification) {
        let changed = simplify != self.ground_mesh;
        self.ground_mesh = simplify;
        // Kept even when unchanged, as the surveys are: a link that says
        // what the person already has is still their choice.
        if self.surveys.keeps {
            crate::shell::keep_ground_mesh(&simplify);
        }
        if changed {
            tracing::info!(
                ground_mesh = crate::ground_mesh::name(&simplify),
                "the ground mesh is set for the next session"
            );
            self.say(&format!(
                "{} \u{2014} {}",
                crate::ground_mesh::said(&simplify),
                crate::ground_mesh::TAKES_EFFECT_NEXT_SESSION
            ));
        }
        self.draw_soon();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::steer::SurveyAsk;

    fn offered() -> Vec<SurveyChoice> {
        ["fr.ign.lidar-hd", "ch.swisstopo.alti"]
            .iter()
            .enumerate()
            .map(|(n, id)| SurveyChoice {
                id: (*id).to_owned(),
                name: (*id).to_owned(),
                terrain: crate::embed::TerrainChoice {
                    asset: -(n as i64) - 11,
                    cache: format!("survey-{id}"),
                },
                attribution: "© someone".to_owned(),
                provider: None,
                depicts: None,
                covers: None,
                note: None,
            })
            .collect()
    }

    /// **Every survey the host offers is off until it is switched on**, and
    /// a session with nothing chosen keeps nothing to ask for.
    #[test]
    fn what_is_offered_is_off_unless_it_was_chosen() {
        let none = Surveys::new(&offered(), &SurveyTerrain::Off, true);
        assert_eq!(none.bits(), 0);
        assert_eq!(none.chosen(), SurveyTerrain::Off);
        let one = Surveys::new(
            &offered(),
            &SurveyTerrain::Chosen(vec!["ch.swisstopo.alti".to_owned()]),
            true,
        );
        assert_eq!(one.bits(), 0b10);
        assert_eq!(
            one.chosen(),
            SurveyTerrain::Chosen(vec!["ch.swisstopo.alti".to_owned()])
        );
        // Automatic is every one of them, so every switch is on.
        let all = Surveys::new(&offered(), &SurveyTerrain::Automatic, true);
        assert_eq!(all.bits(), 0b11);
        assert_eq!(
            Surveys::new(&[], &SurveyTerrain::Automatic, false).bits(),
            0
        );
    }

    /// A switch names the set that is kept: one on from nothing is that one
    /// alone, the last one off is off again, and a survey this session does
    /// not list is a sentence rather than a silent nothing.
    #[test]
    fn a_switch_names_the_set_that_is_kept() {
        let none = Surveys::new(&offered(), &SurveyTerrain::Off, true);
        assert_eq!(
            none.asked(SurveyAsk::One {
                asset: -11,
                on: true
            }),
            Ok(SurveyTerrain::Chosen(vec!["fr.ign.lidar-hd".to_owned()]))
        );
        assert_eq!(
            none.asked(SurveyAsk::Automatic),
            Ok(SurveyTerrain::Automatic)
        );
        assert_eq!(none.asked(SurveyAsk::Off), Ok(SurveyTerrain::Off));
        let all = Surveys::new(&offered(), &SurveyTerrain::Automatic, true);
        assert_eq!(
            all.asked(SurveyAsk::One {
                asset: -11,
                on: false
            }),
            Ok(SurveyTerrain::Chosen(vec!["ch.swisstopo.alti".to_owned()])),
            "switching one off from automatic names every other"
        );
        let one = Surveys::new(
            &offered(),
            &SurveyTerrain::Chosen(vec!["fr.ign.lidar-hd".to_owned()]),
            true,
        );
        assert_eq!(
            one.asked(SurveyAsk::One {
                asset: -11,
                on: false
            }),
            Ok(SurveyTerrain::Off),
            "the last one switched off asks nothing of anyone again"
        );
        assert!(one.asked(SurveyAsk::One { asset: 7, on: true }).is_err());
    }

    /// **A survey switched off in the menu is kept as off** — the very
    /// surveys the viewer ships with, by the ids and the asset numbers the
    /// menu gives them, not the short names a unit test makes up.
    ///
    /// The one the person reported: the LiDAR menu's IGN entry switched off,
    /// and `~/Library/Application Support/Tuile/survey-terrain` still naming
    /// it. Whatever the globe does with the choice, the choice that is kept
    /// is the choice that was made.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_built_in_survey_switched_off_is_kept_as_off() {
        let built_in = crate::built_in_sources::catalogue().expect("the built-in catalogue");
        let offered =
            crate::catalogue::survey_listing(&built_in, &crate::catalogue::Provided::everything());
        let ign = offered
            .iter()
            .find(|survey| survey.id == "fr.ign.lidar-hd-terrain")
            .expect("the IGN LiDAR HD terrain is one of the built-in surveys");
        assert_eq!(ign.note, None, "it is drawable with what is provided");
        let asset = ign.terrain.asset;
        let kept = SurveyTerrain::Chosen(vec!["fr.ign.lidar-hd-terrain".to_owned()]);
        let surveys = Surveys::new(&offered, &kept, true);
        assert_eq!(surveys.chosen(), kept, "the kept choice is the one shown");
        assert_eq!(
            surveys.asked(SurveyAsk::One { asset, on: false }),
            Ok(SurveyTerrain::Off),
            "the last survey switched off is off again"
        );
        // And the menu's own reading of it: the bit the switch shows must be
        // the bit the click reads, or a click sends `on` again and nothing
        // ever goes off.
        let index = offered
            .iter()
            .position(|survey| survey.id == "fr.ign.lidar-hd-terrain")
            .expect("its place in the list");
        let state = crate::menu::State {
            surveys: surveys.bits(),
            ..crate::menu::State::default()
        };
        assert!(state.survey_on(index), "the menu shows it on");
        assert_eq!(
            crate::menu::Ask::ToggleSurvey { index, asset }.command(&state),
            crate::steer::Command::Surveys(SurveyAsk::One { asset, on: false }),
            "clicking the item switches it off"
        );
    }
}
