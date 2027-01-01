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
//! Unlike a tileset, a survey is not a source the scene gains beside the
//! globe: it is part of the relief, and the relief settles how deep the
//! quadtree divides. So a switch here cannot be half-laid into the globe
//! that is standing — the globe is **composed again** around the surveys
//! chosen, and the two stand in the same scene until the new one covers the
//! view:
//!
//! 1. the choice is kept (`crate::shell::keep_survey_terrain`) and told to
//!    the host (`ViewerHost::lay_surveys`), which is where a survey switched
//!    off stops being resolved, selected or asked for at all;
//! 2. the window takes a free tag, **hides** it, and asks the session for a
//!    globe under it (`Started::compose_globe_again`): it loads behind the
//!    picture, with the globe on screen still drawing;
//! 3. when it holds as much of the pinned floor as the globe it replaces
//!    (`crate::survey_terrain::takes_over`), one frame shows it and hides
//!    the old one, which then leaves the scene — new first, old after.
//!
//! At no point is there a frame with neither, and at no point are two
//! globes of the same world drawn over one another.
//!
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

/// A globe being composed again around the surveys now chosen, while the
/// one on screen keeps drawing. See the module.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct Recomposing {
    /// On its way from the session's runtime; `None` once it has arrived.
    coming: Option<tokio::sync::oneshot::Receiver<Result<crate::shell::Joined, String>>>,
    /// Composed and in the scene under [`Self::tag`], hidden, loading behind
    /// the picture; `None` until it has arrived.
    joined: Option<crate::shell::Joined>,
    /// The scene tag it joins under, hidden from the moment it was chosen.
    tag: u8,
    /// The globe on screen, which it replaces when it covers the view.
    replacing: u8,
    /// When it was asked for — the start of the wait a person sees.
    asked: web_time::Instant,
    /// The choice it is composed with, to compare with the choice that
    /// stands when it lands.
    chosen: SurveyTerrain,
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

    /// What the relief is now, in the words the viewer says it in: the
    /// surveys laid, or the world's own relief where none is.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) fn said(&self, chosen: &SurveyTerrain) -> String {
        let laid: Vec<&str> = self
            .slots
            .iter()
            .filter(|slot| chosen.includes(slot.id()))
            .map(|slot| slot.choice.name.as_str())
            .collect();
        if laid.is_empty() {
            return "the world's own relief".to_owned();
        }
        laid.join(" · ")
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

    /// Switches the surveys as `ask` says, on the globe in front of the
    /// person. See the module.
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
            tracing::info!(survey_terrain = chosen.name(), "survey terrain switched");
            self.compose_the_globe_again();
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

    /// Starts composing the globe again around the surveys now chosen,
    /// unless one is already on its way — then it is started when that one
    /// has taken over, from whatever the choice is by then.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn compose_the_globe_again(&mut self) {
        // Nothing to compose again: the globe on its way up is composed with
        // the choice as it stands, by the launch itself.
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let chosen = self.surveys.chosen();
        // The one call that takes a survey out of the world: what the host
        // answers from here on names only the surveys chosen.
        session.plan.host.lay_surveys(&chosen);
        if self.recomposing.is_some() {
            return;
        }
        let Some(tag) = crate::shell::free_tag(&session.scene) else {
            self.say("the scene is full; close a 3D Tiles layer and try again");
            return;
        };
        // Hidden before it exists: a bit of the window's own mask, so there
        // is no turn of the loop on which the new globe could be drawn over
        // the old one.
        if let Some(active) = self.active.as_mut() {
            active.pump.hide_source(tag, true);
        }
        let plan = self
            .imagery_plan
            .as_ref()
            .map_or_else(Default::default, tuile_planetary::ImageryPlanHandle::get);
        let coming = session.compose_globe_again(tag, self.imagery.layer, plan);
        tracing::info!(
            survey_terrain = chosen.name(),
            tag,
            replacing = session.globe_tag,
            "composing the globe again"
        );
        self.recomposing = Some(Recomposing {
            coming: Some(coming),
            joined: None,
            tag,
            replacing: session.globe_tag,
            asked: web_time::Instant::now(),
            chosen,
        });
        self.say("laying the relief…");
    }

    /// A browser's globe lives in its worker, which composes it: the page
    /// shows no LiDAR menu, so nothing asks for this there yet.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn compose_the_globe_again(&mut self) {}

    /// Takes the globe composed again, on whatever turn of the loop it
    /// arrives, and shows it on the frame it covers the view
    /// (`crate::survey_terrain::takes_over`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn take_the_globe(&mut self) {
        let Some(mut recomposing) = self.recomposing.take() else {
            return;
        };
        if let Some(coming) = recomposing.coming.as_mut() {
            use tokio::sync::oneshot::error::TryRecvError;
            match coming.try_recv() {
                Ok(Ok(globe)) => {
                    recomposing.coming = None;
                    recomposing.joined = Some(globe);
                }
                Ok(Err(why)) => {
                    tracing::error!("the globe was not composed again: {why}");
                    self.say("the relief could not be laid; the globe is as it was");
                    self.forget_the_globe(recomposing.tag);
                    return;
                }
                Err(TryRecvError::Closed) => {
                    tracing::error!("the globe composed again never arrived");
                    self.forget_the_globe(recomposing.tag);
                    return;
                }
                Err(TryRecvError::Empty) => {
                    self.recomposing = Some(recomposing);
                    return;
                }
            }
        }
        if !self.the_globe_covers(&recomposing) {
            self.recomposing = Some(recomposing);
            return;
        }
        self.show_the_globe(recomposing);
    }

    /// Whether the globe waiting under its tag may take the screen: what it
    /// holds of the pinned floor against what the globe on screen holds
    /// (`crate::survey_terrain::takes_over`). Until the window's device
    /// exists there is no floor to count and nothing is shown.
    #[cfg(not(target_arch = "wasm32"))]
    fn the_globe_covers(&self, recomposing: &Recomposing) -> bool {
        let (Some(active), Some(level)) = (self.active.as_ref(), self.warmup.pinned_level) else {
            return false;
        };
        crate::survey_terrain::takes_over(
            active
                .pump
                .prepared_through_level_of(recomposing.tag, level),
            active
                .pump
                .prepared_through_level_of(recomposing.replacing, level),
            recomposing.asked.elapsed(),
        )
    }

    /// Shows the globe composed again and takes the one it replaces off the
    /// screen and out of the scene — **in that order, in one frame**: a
    /// replacement may overlap, it may never leave a gap.
    #[cfg(not(target_arch = "wasm32"))]
    fn show_the_globe(&mut self, recomposing: Recomposing) {
        let Recomposing {
            joined,
            tag,
            replacing,
            asked,
            chosen,
            ..
        } = recomposing;
        let Some(joined) = joined else { return };
        if let Some(active) = self.active.as_mut() {
            active.pump.hide_source(tag, false);
            active.pump.hide_source(replacing, true);
        }
        if let Some(session) = self.session.as_mut() {
            session.take_on_the_globe(joined);
            session.leave_the_scene(replacing);
        }
        if let Some(session) = self.session.as_ref() {
            self.controller = self.controller.clone().with_ground(session.heights.clone());
            self.layer_budget = session.layer_budget.clone();
            self.imagery_plan = session.imagery_plan().cloned();
        }
        self.fit_the_layer_budget();
        self.declare_the_fallbacks(self.imagery.layer);
        tracing::info!(
            survey_terrain = chosen.name(),
            tag,
            replaced = replacing,
            seconds = asked.elapsed().as_secs_f32(),
            "the globe composed again is the one on screen"
        );
        let said = format!("relief: {}", self.surveys.said(&chosen));
        self.say(&said);
        self.draw_soon();
        // Switched again while this one was coming: the choice that stands
        // is the one to compose for.
        if self.surveys.chosen() != chosen {
            self.compose_the_globe_again();
        }
    }

    /// Forgets a globe that never came: its tag is nobody's, and the globe
    /// on screen is the one that was already there.
    #[cfg(not(target_arch = "wasm32"))]
    fn forget_the_globe(&mut self, tag: u8) {
        if let Some(active) = self.active.as_mut() {
            active.pump.hide_source(tag, false);
        }
        // The choice stands even though the globe does not: switching again
        // composes again, and the kept choice is the person's.
        self.recomposing = None;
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
