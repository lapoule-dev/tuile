// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! When the imagery crossfade starts a fade (`BudgetConfig::imagery_fade_start`,
//! laws 13 and 14 of `docs/explorations/imagery-crossfade.md`), measured on
//! a phone under the hands that showed the fault: a camera that tilts and
//! turns about a point at a constant distance, one that zooms in and out,
//! and one that stops and lets its late pictures land. Counted from the
//! draw set itself, step by step: the fades started, the drapes beside a
//! worn one, the meshes inside a fade, and whether what each fade started
//! from was coarser, as sharp or finer than the picture it went to.

use std::collections::BTreeSet;

use tuile_budget::{Decisions, DrawItem, FadeDuring, FadeStart, LayerId, Micros, ResourceId};

use super::detmath;
use super::scenarios::home;
use super::server::{Profile, Sim};
use super::world::Camera;

/// The camera `dist` metres from the point `home` looks at, `pitch` below
/// the horizon, `heading` round it: the point stays where it is on screen.
fn about(dist: f64, pitch: f64, heading: f64) -> Camera {
    let h0 = home();
    // The ground point under `home`'s line of sight.
    let reach = h0.h / h0.pitch.tan();
    let (tx, ty) = (h0.x + reach, h0.y);
    let flat = dist * pitch.cos();
    Camera {
        x: tx - flat * heading.cos(),
        y: ty - flat * heading.sin(),
        h: dist * pitch.sin(),
        heading,
        pitch,
    }
}

/// The distance of `home` from the point it looks at.
fn home_dist() -> f64 {
    let h0 = home();
    h0.h / h0.pitch.sin()
}

/// A triangle wave between −1 and 1, period `p`: a hand that goes back
/// and forth at a steady speed.
fn wave(t: f64, p: f64) -> f64 {
    let k = (t / p).fract();
    if k < 0.5 {
        4.0 * k - 1.0
    } else {
        3.0 - 4.0 * k
    }
}

/// A hand that tilts (25° to 65°, every 5 s) and turns (±50°, every 8 s)
/// about a point, at a constant distance.
fn tilt_and_turn(t: f64) -> Camera {
    about(
        home_dist(),
        (45.0 + 20.0 * wave(t, 5.0)).to_radians(),
        (50.0 * wave(t + 2.0, 8.0)).to_radians(),
    )
}

/// A pinch in and out: the distance from a half to twice `home`'s, every
/// 6 s, the angles still.
fn pinch(t: f64) -> Camera {
    let h0 = home();
    about(
        home_dist() * detmath::exp2(wave(t, 6.0)),
        h0.pitch,
        h0.heading,
    )
}

/// What a run's steps showed of the crossfade.
#[derive(Clone, Copy, Debug, Default)]
struct Measure {
    steps: u32,
    /// The need the same as the step before's.
    still: u32,
    changed: u32,
    swapped: u32,
    /// Fades the draw set started showing: a mesh and layer with a drape
    /// beside its worn one, of a start (`Underlay::since`) not seen before.
    started: u32,
    /// Of those, what the fade started from: coarser than the picture worn,
    /// as sharp, finer.
    from_coarser: u32,
    from_equal: u32,
    from_finer: u32,
    /// Of those, pictures drawn over a mesh's own, coarser than it.
    coarser_over: u32,
    spared: u32,
    joined: u32,
    /// Drapes beside a worn one: the most in a step, and all of them.
    under_most: u32,
    under_sum: u64,
    /// Drawn meshes, and those of them inside a fade, over all steps.
    meshes: u64,
    fading: u64,
    /// The most starts one mesh and layer was showing at once.
    piled_most: u32,
    /// The levels the picture was drawn under its need once the camera had
    /// rested as long as a fade asks (`FadeStart::DEFAULT.rest`), and on
    /// the last step: what is between them landed late, at rest.
    under_at_rest: Option<u32>,
    under_last: u32,
}

impl Measure {
    /// Whether a picture landed late on the camera at rest.
    fn landed_late(&self) -> bool {
        self.under_at_rest.is_some_and(|u| u > self.under_last)
    }

    fn add(&mut self, d: &Decisions, still: bool, seen: &mut BTreeSet<(ResourceId, LayerId, u64)>) {
        self.steps += 1;
        self.still += u32::from(still);
        self.changed += d.stats.drapes_changed;
        self.swapped += d.stats.meshes_swapped;
        self.spared += d.stats.fades_spared;
        self.joined += d.stats.fades_joined;
        let n = d.draw.under.len() as u32;
        self.under_most = self.under_most.max(n);
        self.under_sum += u64::from(n);
        self.meshes += d.draw.items.len() as u64;
        let mut now = BTreeSet::new();
        for stack in d
            .draw
            .under
            .chunk_by(|a, b| (a.mesh, a.layer) == (b.mesh, b.layer))
        {
            let (mesh, layer) = (stack[0].mesh, stack[0].layer);
            let top = d
                .draw
                .get(mesh)
                .and_then(|i| i.drape(layer))
                .map(|c| c.level);
            let starts: BTreeSet<u64> = stack.iter().map(|u| u.since.0).collect();
            self.piled_most = self.piled_most.max(starts.len() as u32);
            for since in starts {
                now.insert((mesh, layer, since));
                if seen.contains(&(mesh, layer, since)) {
                    continue;
                }
                self.started += 1;
                // The picture the fade leaves: the one of that start
                // nearest the worn one.
                let from = stack.iter().rev().find(|u| u.since.0 == since);
                let (Some(from), Some(top)) = (from, top) else {
                    continue;
                };
                match from.level.cmp(&top) {
                    std::cmp::Ordering::Less => self.from_coarser += 1,
                    std::cmp::Ordering::Equal => self.from_equal += 1,
                    std::cmp::Ordering::Greater => self.from_finer += 1,
                }
                self.coarser_over += u32::from(from.over && from.level < top);
            }
        }
        let inside: BTreeSet<ResourceId> = d.draw.under.iter().map(|u| u.mesh).collect();
        self.fading += inside.len() as u64;
        *seen = now;
    }

    fn line(&self) -> String {
        let per = |n: u64| n as f64 / f64::from(self.steps.max(1));
        format!(
            "{:>5} {:>5} {:>7} {:>7} {:>7} {:>8} {:>6} {:>6} {:>7} {:>6} {:>6} {:>5} {:>6.1} {:>6.1} {:>5}",
            self.steps,
            self.still,
            self.changed,
            self.swapped,
            self.started,
            self.from_coarser,
            self.from_equal,
            self.from_finer,
            self.coarser_over,
            self.spared,
            self.joined,
            self.under_most,
            per(self.under_sum),
            100.0 * self.fading as f64 / self.meshes.max(1) as f64,
            self.piled_most,
        )
    }
}

const HEAD: &str = "steps still changed swapped started f.coarse f.same f.fine c.over spared joined u.max u.mean inside% piled";

/// Steps `script` for `secs`, measuring.
fn measure(sim: &mut Sim, secs: f64, script: &dyn Fn(f64) -> Camera) -> Measure {
    let mut m = Measure::default();
    let mut seen = BTreeSet::new();
    let mut last = None;
    let end = sim.now.plus(Micros((secs * 1e6) as u64));
    let t0 = sim.now.0 as f64 / 1e6;
    let rest = FadeStart::DEFAULT.rest.expect("a fade asks for rest");
    let mut moved = sim.now;
    while sim.now < end {
        let now = sim.now;
        let cam = script(now.0 as f64 / 1e6 - t0);
        let (_, d) = sim.step(cam);
        m.add(&d, last == Some(cam), &mut seen);
        if last != Some(cam) {
            moved = now;
            m.under_at_rest = None;
        } else if now.since(moved) >= rest {
            m.under_at_rest
                .get_or_insert(d.stats.deficit.under_levels());
        }
        m.under_last = d.stats.deficit.under_levels();
        last = Some(cam);
    }
    m
}

/// A phone as the viewer sizes it, settled at `home`.
fn settled(start: FadeStart, fade: Option<Micros>) -> Sim {
    let mut p = Profile::handheld_viewer().fading_from(start);
    if let Some(fade) = fade {
        p.budget.imagery_fade = fade;
        p.budget.imagery_fade_lag = Micros::ZERO;
    }
    let mut sim = Sim::new(p, 7);
    let at = tilt_and_turn(0.0);
    sim.run(1.0, &|_| at);
    sim.run_to_rest(at, 30.0);
    sim
}

/// The hands measured: thirty seconds of tilt and turn, thirty of pinch,
/// then a hand that tilts and turns for five seconds and stops, the ten
/// seconds after the stop counted; then a jump to ground never seen, and
/// the ten seconds its pictures take to land.
fn hands(start: FadeStart, fade: Option<Micros>) -> [(&'static str, Measure); 4] {
    let mut sim = settled(start, fade);
    let turn = measure(&mut sim, 30.0, &tilt_and_turn);
    let mut sim = settled(start, fade);
    let pinched = measure(&mut sim, 30.0, &|t| pinch(t + 1.5));
    let mut sim = settled(start, fade);
    sim.run(5.0, &|t| tilt_and_turn(t - 1.0));
    let stop = tilt_and_turn(sim.now.0 as f64 / 1e6 - 1.0);
    let stopped = measure(&mut sim, 10.0, &|_| stop);
    let far = Camera {
        x: stop.x - 300_000.0,
        y: stop.y + 200_000.0,
        ..stop
    };
    let jumped = measure(&mut sim, 10.0, &|_| far);
    [
        ("tilt and turn, 30 s", turn),
        ("pinch in and out, 30 s", pinched),
        ("the 10 s after a stop", stopped),
        ("a jump, then 10 s still", jumped),
    ]
}

/// The tilt and turn, carried onward over ground it has not seen: the
/// point it looks at moves ahead a tenth of its distance a second. Over
/// the ground it sweeps again and again, the pictures land while the hand
/// still moves (a tile a level coarse waits from its level's change, not
/// its place's); at the leading edge some are always on their way.
fn tilt_and_turn_onward(t: f64) -> Camera {
    let c = tilt_and_turn(t);
    Camera {
        x: c.x + home_dist() / 10.0 * t,
        ..c
    }
}

/// The hand carried onward, stopped after each of several times of tilt
/// and turn, the ten seconds after each stop counted: whether a picture is
/// late at the instant of one stop is the network's luck, and no law of
/// the fade.
fn stops(start: FadeStart) -> Vec<(f64, Measure)> {
    [5.0, 6.0, 7.0, 8.0, 10.0, 12.0]
        .into_iter()
        .map(|secs| {
            let mut sim = settled(start, None);
            let _ = measure(&mut sim, secs, &tilt_and_turn_onward);
            let stop = tilt_and_turn_onward(secs);
            (secs, measure(&mut sim, 10.0, &|_| stop))
        })
        .collect()
}

/// The items drawn at each step of ten seconds of tilt and turn, the
/// crossfade on or off from the hand's first step. Both settle with it
/// off: a fade while the view settles is the rule's own, and the pictures
/// it keeps a moment longer are another state for the hand to start from.
fn drawn_under_the_hand(start: FadeStart, seed: u64, fading: bool) -> Vec<Vec<DrawItem>> {
    let mut p = Profile::handheld_viewer().fading_from(start);
    let fade = std::mem::replace(&mut p.budget.imagery_fade, Micros::ZERO);
    assert!(fade > Micros::ZERO, "the crossfade is on by default");
    let mut sim = Sim::new(p, seed);
    let at = tilt_and_turn(0.0);
    sim.run(1.0, &|_| at);
    sim.run_to_rest(at, 30.0);
    if fading {
        sim.budget.set_imagery_fade(fade);
    }
    let mut items = Vec::new();
    let end = sim.now.plus(Micros::from_secs(10));
    let t0 = sim.now.0 as f64 / 1e6;
    while sim.now < end {
        let (_, d) = sim.step(tilt_and_turn(sim.now.0 as f64 / 1e6 - t0));
        items.push(d.draw.items);
    }
    items
}

/// The rules compared.
fn rules() -> Vec<(&'static str, FadeStart, Option<Micros>)> {
    let every = FadeStart::EVERY_CHANGE;
    vec![
        ("every change (before)", every, None),
        ("fade off (imagery_fade 0)", every, Some(Micros::ZERO)),
        ("default", FadeStart::DEFAULT, None),
        (
            "at rest only",
            FadeStart {
                rest: FadeStart::DEFAULT.rest,
                ..every
            },
            None,
        ),
        (
            "landings only",
            FadeStart {
                landings_only: true,
                ..every
            },
            None,
        ),
        (
            "sharper only",
            FadeStart {
                finer_by: 1,
                ..every
            },
            None,
        ),
        (
            "two levels sharper only",
            FadeStart {
                finer_by: 2,
                ..every
            },
            None,
        ),
        (
            "one at a time only",
            FadeStart {
                during: FadeDuring::Retarget,
                quiet: FadeStart::DEFAULT.quiet,
                ..every
            },
            None,
        ),
        (
            "default, no quiet",
            FadeStart {
                quiet: Micros::ZERO,
                ..FadeStart::DEFAULT
            },
            None,
        ),
        (
            "default, any direction",
            FadeStart {
                finer_by: 0,
                ..FadeStart::DEFAULT
            },
            None,
        ),
    ]
}

/// The table, for the record: every rule under every hand.
#[test]
#[ignore = "a report: --ignored --nocapture, in release"]
fn fade_start_report() {
    for (name, start, fade) in rules() {
        eprintln!("rule: {name}");
        eprintln!("{:<24} {HEAD}", "hand");
        for (hand, m) in hands(start, fade) {
            eprintln!("{hand:<24} {}", m.line());
        }
    }
}

/// By default a hand that tilts, turns or pinches starts no fade at all —
/// no drape beside a worn one at any step, as with the crossfade off — and
/// the pictures that land once it has stopped, or on ground it jumped to,
/// still fade in, each mesh in one fade at a time and never from a
/// picture as sharp or sharper. A stop after which nothing lands late has
/// nothing to fade: the hand, carried onward over ground it has not seen,
/// is stopped at several instants, every stop with a late picture fades
/// it, and most of them have one.
/// Red where a fade is asked of every change: the same hands keep most of
/// the screen inside a fade for as long as they move (lapoule-dev/tuile#449).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_moving_hand_starts_no_fade_and_a_landing_at_rest_still_fades() {
    let [turn, pinched, stopped, jumped] = hands(FadeStart::DEFAULT, None);
    for (hand, m) in [turn, pinched] {
        assert_eq!(m.still, 0, "{hand}: the hand moves at every step");
        assert!(
            m.changed + m.swapped > 500 && m.spared > 500,
            "{hand}: the pictures do change under it: {m:?}"
        );
        assert_eq!(
            (m.started, m.under_most, m.fading),
            (0, 0, 0),
            "{hand}: a fade under a moving hand: {m:?}"
        );
    }
    let stops = stops(FadeStart::DEFAULT);
    let late = stops.iter().filter(|(_, m)| m.landed_late()).count();
    assert!(
        2 * late > stops.len(),
        "pictures landed late after {late} stops of {}: the scenario proves nothing",
        stops.len()
    );
    assert!(jumped.1.landed_late(), "nothing landed late on new ground");
    let stopped = (stopped.0.to_string(), stopped.1);
    let jumped = (jumped.0.to_string(), jumped.1);
    let stops = stops
        .into_iter()
        .map(|(secs, m)| (format!("a stop after {secs} s"), m));
    for (hand, m) in [stopped, jumped].into_iter().chain(stops) {
        assert!(
            m.started > 0 || !m.landed_late(),
            "{hand}: no landing faded at rest: {m:?}"
        );
        assert_eq!(
            (m.from_finer, m.from_equal),
            (0, 0),
            "{hand}: a fade from a picture as sharp or sharper: {m:?}"
        );
        assert!(m.piled_most <= 1, "{hand}: two fades on a mesh: {m:?}");
    }
    // The rule only ever leaves a fade out: under the hand, every step
    // draws the items of a run with the crossfade off.
    for seed in [7, 1, 2, 3, 4, 5, 6, 8] {
        let by_default = drawn_under_the_hand(FadeStart::DEFAULT, seed, true);
        let off = drawn_under_the_hand(FadeStart::DEFAULT, seed, false);
        let differs = by_default.iter().zip(&off).position(|(a, b)| a != b);
        assert_eq!(
            differs, None,
            "seed {seed}: not the draw set of a run with the fade off"
        );
    }
    // What the rule replaces, on the same hands.
    let [turn, pinched, ..] = hands(FadeStart::EVERY_CHANGE, None);
    for (hand, m) in [turn, pinched] {
        assert!(
            m.started > 500 && m.under_most > 100,
            "{hand}: the measure no longer sees the fault: {m:?}"
        );
    }
}
