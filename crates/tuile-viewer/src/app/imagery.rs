// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Changing the imagery under a running session.
//!
//! The window's part of a switch is small, and all of it is here: ask, say
//! so, take the answer when it comes, and watch the new picture cross the
//! screen. Everything that keeps the ground covered meanwhile is the engine's
//! — `tuile_planetary::SwitchableImagery` and the geometry server's refresh —
//! and the window could not uncover a tile if it tried: it never drops one.
//!
//! One switch at a time. A second one asked for while the first is still
//! resolving waits its turn and replaces any other that was waiting: only the
//! last layer a person asked for matters, and two resolutions racing each
//! other would settle on whichever happened to finish last.

use web_time::Instant;

use super::App;
use crate::embed::ImageryChoice;

/// Which layer is draped, and a change on its way.
pub(super) struct Imagery {
    /// The host's layers, in its order.
    pub(super) layers: &'static [ImageryChoice],
    /// The layer being served: an index into `layers`.
    pub(super) layer: usize,
    /// The imagery generation being served, as tiles are stamped with it:
    /// what a drawn tile's `imagery_source` is compared against.
    pub(super) generation: u32,
    /// The layer asked for and still resolving.
    asking: Option<usize>,
    /// The layer asked for while another was resolving.
    waiting: Option<usize>,
    /// The layer being served asked for again — every drape prepared anew,
    /// in a new form of the same pictures (`compression`) — while another
    /// was resolving: done once it has, unless a change of layer waiting
    /// does it anyway.
    again: bool,
    /// A switch that has been made and has not finished crossing the screen:
    /// when it was asked for, and the most imagery the GPU held on the way.
    turning: Option<Turning>,
    /// How many of the tiles last drawn wear another layer's pictures.
    pub(super) old: usize,
}

struct Turning {
    asked: Instant,
    /// Imagery bytes on the GPU when the switch was made, and the most seen
    /// since: for a while the old picture and the new are both there.
    before: usize,
    peak: usize,
}

impl Imagery {
    pub(super) fn new(layers: &'static [ImageryChoice], layer: usize) -> Self {
        Self {
            layers,
            layer,
            generation: 0,
            asking: None,
            waiting: None,
            again: false,
            turning: None,
            old: 0,
        }
    }

    /// How many of the `drawn` tiles on screen wear a layer that is on its way
    /// out: every one of them while the next is resolving.
    pub(super) fn former(&self, drawn: usize) -> usize {
        if self.asking.is_some() {
            drawn
        } else {
            self.old.min(drawn)
        }
    }

    /// The layer after the one a person last asked for, round the list;
    /// `None` when there is nothing to go round.
    pub(super) fn next(&self) -> Option<usize> {
        let from = self.waiting.or(self.asking).unwrap_or(self.layer);
        let count = self.layers.len();
        // The next layer that can be chosen, round the list.
        (1..count)
            .map(|step| (from + step) % count)
            .find(|&i| self.layers[i].can_be_chosen())
    }

    /// Notes that `layer` was asked for. Returns whether to start resolving
    /// it now — `false` when it is already the layer, or when another is
    /// resolving and this one has taken the place in the queue.
    pub(super) fn ask(&mut self, layer: usize) -> bool {
        if !self
            .layers
            .get(layer)
            .is_some_and(ImageryChoice::can_be_chosen)
        {
            return false;
        }
        if self.asking.is_some() {
            self.waiting = Some(layer);
            return false;
        }
        if layer == self.layer {
            return false;
        }
        self.asking = Some(layer);
        true
    }

    /// Notes that the layer being served is asked for again: a new
    /// generation of the same pictures, every drape prepared anew and the old
    /// one worn until its replacement is drawable. Returns the layer to
    /// resolve now — `None` when another resolution is running, after which
    /// it is done ([`Self::answered`]).
    pub(super) fn ask_again(&mut self) -> Option<usize> {
        if self.asking.is_some() {
            self.again = true;
            return None;
        }
        self.asking = Some(self.layer);
        Some(self.layer)
    }

    /// Notes how the resolution that was running ended. Returns the layer to
    /// resolve next, if one was waiting and is still a change, or if the
    /// layer served was asked for again meanwhile.
    pub(super) fn answered(&mut self, layer: usize, generation: Option<u64>) -> Option<usize> {
        self.asking = None;
        if let Some(generation) = generation {
            self.layer = layer;
            // Truncated as the engine truncates it: see `ImageryLayer::source`.
            self.generation = generation as u32;
        }
        let again = std::mem::take(&mut self.again);
        // A change of layer waiting is a new generation too: it prepares
        // every drape anew by itself.
        if let Some(next) = self.waiting.take() {
            if self.ask(next) {
                return Some(next);
            }
        }
        if again {
            return self.ask_again();
        }
        None
    }
}

impl App {
    /// Drapes the host's layer `layer`, if it is not already draped.
    pub(super) fn drape(&mut self, layer: usize) {
        let Some(choice) = self.imagery.layers.get(layer) else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            self.say("the globe is still starting");
            return;
        };
        if !self.imagery.ask(layer) {
            return;
        }
        session.switcher.ask(layer, choice);
        self.say(&format!("imagery: {}…", choice.name));
    }

    /// Takes the answer to a switch that was asked for, on whatever turn of
    /// the loop it arrives.
    pub(super) fn take_the_imagery(&mut self) {
        while let Some(switched) = self.session.as_ref().and_then(|s| s.switcher.poll()) {
            let name = self
                .imagery
                .layers
                .get(switched.layer)
                .map_or("?", |l| l.name.as_str());
            let next = match switched.outcome {
                Ok(generation) => {
                    let before = self.imagery_bytes();
                    self.imagery.turning = Some(Turning {
                        asked: switched.asked,
                        before,
                        peak: before,
                    });
                    self.say(&format!("imagery: {name}"));
                    self.declare_the_fallbacks(switched.layer);
                    self.imagery.answered(switched.layer, Some(generation))
                }
                // Nothing changed, and nothing was taken off the screen to
                // find that out.
                Err(why) => {
                    tracing::error!("imagery {name:?} is not available: {why}");
                    self.say(&format!("imagery {name} is not available"));
                    self.imagery.answered(switched.layer, None)
                }
            };
            if let (Some(next), Some(session)) = (next, self.session.as_ref()) {
                session.switcher.ask(next, &self.imagery.layers[next]);
            }
        }
    }

    /// Puts layer `layer`'s fallback specification in force: its substitute
    /// drawn on the far tiles, or none. Sent only by a host some layer of
    /// which has a substitute: every other session's stream is as it was.
    pub(super) fn declare_the_fallbacks(&mut self, layer: usize) {
        if !self.imagery.layers.iter().any(|l| l.substitute.is_some()) {
            return;
        }
        let Some(spec) = self.imagery.layers.get(layer).map(ImageryChoice::fallbacks) else {
            return;
        };
        if let Some(session) = self.session.as_mut() {
            // Best effort: a closed stream means the session is over.
            let _ = tuile_core::protocol::GeometryStream::send(
                &session.stream,
                tuile_core::protocol::ClientMessage::Fallbacks(spec),
            );
        }
    }

    /// Imagery bytes on the GPU right now: distinct textures, counted once.
    fn imagery_bytes(&self) -> usize {
        self.active.as_ref().map_or(0, |active| {
            active
                .gpu
                .imagery
                .lock()
                .map_or(0, |textures| textures.live().1)
        })
    }

    /// Watches a switch cross the screen, and says when it has.
    ///
    /// `old` is how many of the tiles just drawn still wear another layer's
    /// imagery. A switch is over on the first frame that draws none — which is
    /// the number worth reporting, since it is what a person waits for: not
    /// the request, which is a few milliseconds, but the last tile turning.
    pub(super) fn note_the_turn_over(&mut self, old: usize) {
        if self.imagery.turning.is_none() {
            return;
        }
        let now = self.imagery_bytes();
        let Some(turning) = self.imagery.turning.as_mut() else {
            return;
        };
        turning.peak = turning.peak.max(now);
        if old > 0 {
            return;
        }
        const MIB: f64 = 1024.0 * 1024.0;
        // In the journal, which a session started from an icon still writes:
        // this is the one number about a switch worth keeping.
        crate::journal::note(&format!(
            "imagery turned over to {:?} in {:.2} s: {} tiles on screen, imagery on the GPU \
             {:.0} MiB before, {:.0} MiB at most, {:.0} MiB after",
            self.imagery.layers[self.imagery.layer].key,
            turning.asked.elapsed().as_secs_f64(),
            self.drawn.0,
            turning.before as f64 / MIB,
            turning.peak as f64 / MIB,
            now as f64 / MIB,
        ));
        self.imagery.turning = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layers() -> &'static [ImageryChoice] {
        Box::leak(Box::new([
            ImageryChoice::new("a", "A", 1, ""),
            ImageryChoice::new("b", "B", 2, ""),
            ImageryChoice::new("c", "C", 3, ""),
        ]))
    }

    /// One resolution at a time; what is asked meanwhile waits, and only the
    /// last of those is kept.
    /// A layer listed greyed is never asked for, and going round the
    /// layers passes it by.
    #[test]
    fn a_layer_that_cannot_be_chosen_is_passed_by() {
        let mut listed = layers().to_vec();
        listed[1].note = Some("not yet drawable: projected tile matrix set (EPSG:2154)".to_owned());
        let listed: &'static [ImageryChoice] = Box::leak(listed.into_boxed_slice());
        let mut imagery = Imagery::new(listed, 0);
        assert_eq!(imagery.next(), Some(2));
        assert!(!imagery.ask(1));
        assert!(imagery.ask(2));
    }

    #[test]
    fn a_switch_asked_during_another_waits_and_the_last_one_wins() {
        let mut imagery = Imagery::new(layers(), 0);
        assert!(!imagery.ask(0), "already draped");
        assert!(imagery.ask(1));
        assert!(!imagery.ask(2), "one is resolving");
        assert!(!imagery.ask(0), "and this replaces the one waiting");
        // The first lands: the layer and its generation are now served, and
        // the one that waited — layer 0 — is a change again.
        assert_eq!(imagery.answered(1, Some(1)), Some(0));
        assert_eq!((imagery.layer, imagery.generation), (1, 1));
        assert_eq!(imagery.answered(0, Some(2)), None);
        assert_eq!((imagery.layer, imagery.generation), (0, 2));
    }

    /// While the next layer resolves every tile wears the former one; then
    /// those the last frame counted, and no more than it drew.
    #[test]
    fn the_tiles_of_the_former_layer_are_counted() {
        let mut imagery = Imagery::new(layers(), 0);
        assert_eq!(imagery.former(40), 0);
        assert!(imagery.ask(1));
        assert_eq!(imagery.former(40), 40);
        imagery.answered(1, Some(1));
        imagery.old = 25;
        assert_eq!(imagery.former(40), 25);
        assert_eq!(imagery.former(10), 10);
    }

    /// A layer that could not be resolved changes nothing.
    #[test]
    fn a_switch_that_fails_leaves_the_layer_as_it_was() {
        let mut imagery = Imagery::new(layers(), 2);
        assert!(imagery.ask(0));
        assert_eq!(imagery.answered(0, None), None);
        assert_eq!((imagery.layer, imagery.generation), (2, 0));
        assert!(imagery.ask(0), "and it can be asked for again");
    }

    /// The layer served asked for again resolves at once, or — another
    /// resolving — once that one has, unless a change of layer waiting
    /// renews every drape by itself.
    #[test]
    fn the_layer_asked_for_again_waits_its_turn_and_is_not_lost() {
        let mut imagery = Imagery::new(layers(), 1);
        assert_eq!(imagery.ask_again(), Some(1), "nothing resolving: now");
        assert_eq!(imagery.ask_again(), None, "one resolving: later");
        assert_eq!(imagery.answered(1, Some(1)), Some(1), "and then");
        assert_eq!(imagery.answered(1, Some(2)), None);
        assert_eq!((imagery.layer, imagery.generation), (1, 2));
        // Asked again while a change of layer resolves: that change may
        // have taken its generation before the new form was declared, so
        // the layer it lands on is asked again once it has.
        assert!(imagery.ask(2));
        assert_eq!(imagery.ask_again(), None);
        assert_eq!(imagery.answered(2, Some(3)), Some(2));
        assert_eq!(imagery.answered(2, Some(4)), None);
        // With a further change waiting, asked after the new form was
        // declared: that one renews every drape by itself, and goes alone.
        assert!(imagery.ask(0));
        assert_eq!(imagery.ask_again(), None);
        assert!(!imagery.ask(1));
        assert_eq!(imagery.answered(0, Some(5)), Some(1));
        assert_eq!(imagery.answered(1, Some(6)), None);
        assert_eq!((imagery.layer, imagery.generation), (1, 6));
    }

    /// The key goes round the list from the layer last asked for, so two
    /// presses in quick succession are two steps and not the same step twice.
    #[test]
    fn next_goes_round_from_the_layer_last_asked_for() {
        let mut imagery = Imagery::new(layers(), 2);
        assert_eq!(imagery.next(), Some(0));
        assert!(imagery.ask(0));
        assert_eq!(imagery.next(), Some(1));
        assert!(!imagery.ask(1));
        assert_eq!(imagery.next(), Some(2));
        assert_eq!(Imagery::new(&layers()[..1], 0).next(), None);
        assert!(!Imagery::new(layers(), 0).ask(9), "not a layer");
    }
}
