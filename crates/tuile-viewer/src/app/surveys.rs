// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The relief the globe stands on — the world's own, a world relief a
//! catalogue names, or one national LiDAR survey laid over the world's —
//! chosen from the Relief menu, a steering link or a script.
//!
//! **One at a time.** Unlike the 3D Tiles section (`super::tilesets`), which
//! is a set of switches, this is a choice: a survey is read one box at a
//! time from a service of its own, which answers one request per terrain
//! tile and refuses a flood, and two surveys over one ground is two of those
//! asked for every tile of it while only one answer can be the relief. A
//! survey chosen is laid over the world's relief where it reaches and the
//! world's everywhere else, so a choice never leaves a hole.
//!
//! Unlike a tileset, the relief is not a source the scene gains beside the
//! globe: it *is* the globe, and it settles how deep the quadtree divides.
//! So a choice here cannot be half-laid into the globe that is standing —
//! the globe is **composed again** around the relief chosen, and the two
//! stand in the same scene until the new one covers the view:
//!
//! 1. the choice is kept (`crate::shell::keep_survey_terrain`) and told to
//!    the host (`ViewerHost::lay_surveys`), which is where a relief not
//!    chosen stops being resolved, selected or asked for at all;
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

/// One of the session's reliefs, as the host lists it.
pub(super) struct Slot {
    /// What the menu shows and the setting names.
    pub choice: SurveyChoice,
    /// Whether it is the relief chosen. A relief chosen in a session already
    /// open is on here before it is on the globe — the globe is composed
    /// again around it.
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

/// A globe being composed again around the relief now chosen, while the one
/// on screen keeps drawing. See the module.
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

/// The session's reliefs, in the order the host lists them — the world
/// reliefs first, then the surveys — which is the order the menu counts in,
/// so that [`crate::menu::State::relief`] names the item it marks.
#[derive(Default)]
pub(super) struct Surveys {
    pub slots: Vec<Slot>,
    /// Whether the choice is kept for the next session.
    pub keeps: bool,
}

impl Surveys {
    /// The reliefs `offered`, with the one `chosen` marked. A choice kept by
    /// an older session that named several comes down to one
    /// ([`SurveyTerrain::only`]), because the relief is one choice.
    pub(super) fn new(offered: &[SurveyChoice], chosen: &SurveyTerrain, keeps: bool) -> Self {
        let chosen = chosen.only(|id| {
            offered
                .iter()
                .any(|relief| relief.id == id && relief.note.is_none())
        });
        Self {
            slots: offered
                .iter()
                .map(|relief| Slot {
                    on: chosen.includes(&relief.id),
                    choice: relief.clone(),
                })
                .collect(),
            keeps,
        }
    }

    /// Which relief the globe stands on, as the menu counts it: the place of
    /// the chosen one in the list, from one; zero is the world's own.
    pub(super) fn chosen_at(&self) -> usize {
        self.slots
            .iter()
            .position(|slot| slot.on)
            .map_or(0, |at| at + 1)
    }

    /// Every relief the session lists, as the menu shows them: the host's
    /// order, which is the order `crate::menu::State::relief` counts in.
    pub(super) fn offered(&self) -> Vec<SurveyChoice> {
        self.slots.iter().map(|slot| slot.choice.clone()).collect()
    }

    /// The choice as it is kept: the id chosen, or off where none is.
    pub(super) fn chosen(&self) -> SurveyTerrain {
        match self.slots.iter().find(|slot| slot.on) {
            Some(slot) => SurveyTerrain::Chosen(vec![slot.id().to_owned()]),
            None => SurveyTerrain::Off,
        }
    }

    /// What the relief is now, in the words the viewer says it in: the
    /// relief chosen, or the world's own where none is.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) fn said(&self, chosen: &SurveyTerrain) -> String {
        match self.slots.iter().find(|slot| chosen.includes(slot.id())) {
            Some(slot) => slot.choice.name.clone(),
            None => "the world's own relief".to_owned(),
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
                Ok(now.with(&id, on))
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
            tracing::info!(relief = chosen.name(), "the relief is chosen");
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
    /// shows no Relief menu, so nothing asks for this there yet.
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

    /// Two surveys and one world relief, as a host lists them.
    fn offered() -> Vec<SurveyChoice> {
        let mut offered: Vec<SurveyChoice> = ["fr.ign.lidar-hd", "ch.swisstopo.alti"]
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
                world: false,
            })
            .collect();
        offered.push(SurveyChoice {
            id: "world.quantized".to_owned(),
            name: "A world relief".to_owned(),
            terrain: crate::embed::TerrainChoice {
                asset: -21,
                cache: "relief-world.quantized".to_owned(),
            },
            attribution: "© someone".to_owned(),
            provider: None,
            depicts: None,
            covers: None,
            note: None,
            world: true,
        });
        offered
    }

    /// **Every relief the host offers is unchosen until it is chosen**, and
    /// a session with nothing chosen keeps nothing to ask for.
    #[test]
    fn what_is_offered_is_unchosen_unless_it_was_chosen() {
        let none = Surveys::new(&offered(), &SurveyTerrain::Off, true);
        assert_eq!(none.chosen_at(), 0, "zero is the world's own relief");
        assert_eq!(none.chosen(), SurveyTerrain::Off);
        let one = Surveys::new(
            &offered(),
            &SurveyTerrain::Chosen(vec!["ch.swisstopo.alti".to_owned()]),
            true,
        );
        assert_eq!(one.chosen_at(), 2, "the second of the list, counted from 1");
        assert_eq!(
            one.chosen(),
            SurveyTerrain::Chosen(vec!["ch.swisstopo.alti".to_owned()])
        );
        let world = Surveys::new(
            &offered(),
            &SurveyTerrain::Chosen(vec!["world.quantized".to_owned()]),
            true,
        );
        assert_eq!(world.chosen_at(), 3, "a world relief is a relief chosen");
    }

    /// **Never two reliefs at once.** A choice kept by an older session that
    /// named several — which the menu used to allow — comes down to the
    /// first of them that can be drawn, and one choice replaces another
    /// rather than joining it.
    #[test]
    fn only_one_relief_is_ever_chosen() {
        let several = SurveyTerrain::Chosen(vec![
            "ch.swisstopo.alti".to_owned(),
            "fr.ign.lidar-hd".to_owned(),
        ]);
        let kept = Surveys::new(&offered(), &several, true);
        assert_eq!(
            kept.chosen(),
            SurveyTerrain::Chosen(vec!["ch.swisstopo.alti".to_owned()]),
            "a kept set of several comes down to its first drawable"
        );
        assert_eq!(kept.chosen_at(), 2);
        // And choosing another leaves that one alone, not both.
        assert_eq!(
            kept.asked(SurveyAsk::One {
                asset: -11,
                on: true
            }),
            Ok(SurveyTerrain::Chosen(vec!["fr.ign.lidar-hd".to_owned()])),
            "choosing a relief drops the one chosen before"
        );
        // Including a world relief, which is the same one choice.
        assert_eq!(
            kept.asked(SurveyAsk::One {
                asset: -21,
                on: true
            }),
            Ok(SurveyTerrain::Chosen(vec!["world.quantized".to_owned()])),
            "a world relief turns the survey off"
        );
    }

    /// A choice names what is kept: the world's own relief is off, a relief
    /// dropped is off again, and a relief this session does not list is a
    /// sentence rather than a silent nothing.
    #[test]
    fn a_choice_names_what_is_kept() {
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
            Ok(SurveyTerrain::Automatic),
            "a configuration may still ask for automatic"
        );
        assert_eq!(none.asked(SurveyAsk::Off), Ok(SurveyTerrain::Off));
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
            "the relief dropped asks nothing of anyone again"
        );
        assert!(one.asked(SurveyAsk::One { asset: 7, on: true }).is_err());
    }

    /// **A survey dropped in the menu is kept as dropped** — the very
    /// surveys the viewer ships with, by the ids and the asset numbers the
    /// menu gives them, not the short names a unit test makes up.
    ///
    /// The one the person reported: the menu's IGN entry switched off, and
    /// `~/Library/Application Support/Tuile/survey-terrain` still naming it.
    /// Whatever the globe does with the choice, the choice that is kept is
    /// the choice that was made.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_built_in_survey_dropped_is_kept_as_dropped() {
        let built_in = crate::built_in_sources::catalogue().expect("the built-in catalogue");
        let provided = crate::catalogue::Provided::everything();
        let mut offered = crate::catalogue::world_listing(&built_in, &provided);
        offered.extend(crate::catalogue::survey_listing(&built_in, &provided));
        let ign = offered
            .iter()
            .find(|relief| relief.id == "fr.ign.lidar-hd-terrain")
            .expect("the IGN LiDAR HD terrain is one of the built-in surveys");
        assert_eq!(ign.note, None, "it is drawable with what is provided");
        assert!(!ign.world, "a survey, laid over the world's own relief");
        let asset = ign.terrain.asset;
        let kept = SurveyTerrain::Chosen(vec!["fr.ign.lidar-hd-terrain".to_owned()]);
        let surveys = Surveys::new(&offered, &kept, true);
        assert_eq!(surveys.chosen(), kept, "the kept choice is the one shown");
        assert_eq!(
            surveys.asked(SurveyAsk::Off),
            Ok(SurveyTerrain::Off),
            "going back to the world's own relief drops it"
        );
        // And the menu's own reading of it: the item the menu marks must be
        // the item the click reads, or a click marks the wrong line.
        let index = offered
            .iter()
            .position(|relief| relief.id == "fr.ign.lidar-hd-terrain")
            .expect("its place in the list");
        let state = crate::menu::State {
            relief: surveys.chosen_at(),
            ..crate::menu::State::default()
        };
        assert!(state.relief_is(index), "the menu marks it");
        assert_eq!(
            crate::menu::Ask::HostRelief.command(&state),
            crate::steer::Command::Surveys(SurveyAsk::Off),
            "the menu's first item goes back to the world's own relief"
        );
        let _ = asset;
    }

    /// **The surface model is offered beside the bare-ground one.** France's
    /// LiDAR HD publishes both; a person choosing relief chooses between
    /// them, and the menu says which is which.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_built_in_surveys_offer_a_surface_model_and_a_terrain() {
        let built_in = crate::built_in_sources::catalogue().expect("the built-in catalogue");
        let listed =
            crate::catalogue::survey_listing(&built_in, &crate::catalogue::Provided::everything());
        let said = |id: &str| {
            listed
                .iter()
                .find(|relief| relief.id == id)
                .unwrap_or_else(|| panic!("{id} is one of the built-in surveys"))
                .depicts
                .clone()
                .unwrap_or_default()
        };
        assert!(
            said("fr.ign.lidar-hd-terrain").contains("terrain"),
            "the bare-ground model reads as terrain: {:?}",
            said("fr.ign.lidar-hd-terrain")
        );
        assert!(
            said("fr.ign.lidar-hd-surface").contains("surface model"),
            "the surface model says so: {:?}",
            said("fr.ign.lidar-hd-surface")
        );
    }
}
