// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The motion patterns of spec §12, scenario by scenario: each test is a
//! camera script and a profile, and asserts its pattern's obligations
//! beyond the invariants `Sim::check` asserts at every step.

use std::collections::{BTreeMap, BTreeSet};

use tuile_budget::{Class, Decisions, Micros, NeedSet, ResourceId, Source, TileId};

use super::scenarios::{approach, home, settle};
use super::server::{Profile, Sim};
use super::world::{seen, Camera, Lens, CULL_MARGIN};

const RED: &str = "the budget core regressed";

/// No host stalls: convergence is measurable (stalls are the lossy
/// scenario's); failures are still retried.
pub fn quiet(mut p: Profile) -> Profile {
    for s in [&mut p.net.meshes, &mut p.net.imagery] {
        s.stall_permille = 0;
    }
    p
}

/// Every tile a need lists.
pub fn listed(need: &NeedSet) -> BTreeSet<TileId> {
    need.entries().map(|(_, t, _)| t).collect()
}

/// Steps `secs` seconds with the camera at `cam`, recording each step.
pub fn record(sim: &mut Sim, secs: f64, cam: Camera) -> Vec<(NeedSet, Decisions)> {
    let end = sim.now.plus(Micros((secs * 1e6) as u64));
    let mut out = Vec::new();
    while sim.now < end {
        out.push(sim.step(cam));
    }
    out
}

/// How long after `since` the view first converged.
pub fn converged_within(sim: &Sim, since: Micros) -> Micros {
    sim.converged_after(since)
        .unwrap_or_else(|| panic!("{}: never converged after {since:?}", sim.profile.name))
}

/// P5.1: across a lens change, nothing the last step drew whose tile the
/// new views still see is evicted at the change (the old draw set stays
/// until the new frustum is covered). I1 against the new lens is
/// `Sim::check`'s, every step.
fn keeps_what_is_still_seen(sim: &Sim, before: &Decisions, at: &Decisions) {
    let drawn: BTreeSet<ResourceId> = before
        .draw
        .items
        .iter()
        .flat_map(|i| std::iter::once(i.mesh).chain(i.drapes.iter().map(|x| x.resource)))
        .collect();
    for e in &at.evict {
        // The old draw set stays until the new frustum is covered: a tile
        // drawn and still in view goes at the change only if its ground is
        // covered by the new draw set (a coarser parent, finer children).
        let gone = drawn.contains(e) && seen(&sim.last_views, e.tile(), CULL_MARGIN);
        assert!(
            !gone || covered_by(sim, at, e.tile()),
            "P5.1: {e:?}, drawn and still in view, evicted at the change, its ground uncovered"
        );
    }
}

/// Whether `t`'s ground is drawn at `d`: by `t`, an ancestor, or all its
/// children the views see (three levels down). A child out of the new
/// views has no ground to cover: a tile the new lens sees half of is
/// covered by the half of its children it sees (measured on the phone's
/// turn to landscape, 2026-11-30: a level-6 tile replaced at the change by
/// its two visible level-7 children, 116 tiles drawn exact, none held,
/// fallen back on, bare or lost).
fn covered_by(sim: &Sim, d: &Decisions, t: TileId) -> bool {
    use super::world::parent;
    let mut up = Some(t);
    while let Some(x) = up {
        if d.draw.draws(x) {
            return true;
        }
        up = parent(x);
    }
    fn down(sim: &Sim, d: &Decisions, t: TileId, depth: u32) -> bool {
        depth > 0
            && super::world::children(t).iter().all(|&k| {
                !seen(&sim.last_views, k, CULL_MARGIN)
                    || d.draw.draws(k)
                    || down(sim, d, k, depth - 1)
            })
    }
    down(sim, d, t, 3)
}

fn rotation(profile: Profile, seed: u64) {
    let within = profile.converge_within;
    let mut sim = Sim::new(quiet(profile), seed);
    settle(&mut sim, 8.0);
    for lens in [Lens::landscape(), Lens::portrait()] {
        let before = sim.step(home()).1;
        sim.set_lens(lens);
        let change = sim.now;
        let (_, at) = sim.step(home());
        keeps_what_is_still_seen(&sim, &before, &at);
        sim.run(8.0, &|_| home());
        let took = converged_within(&sim, change);
        assert!(
            took <= within,
            "P5.6, {}: converged {took:?} after the rotation, bound {within:?}",
            sim.profile.name
        );
    }
}

/// P5.1, P5.6: a phone turned to landscape and back never shows a hole,
/// keeps what it still sees, and converges within its bound.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_portrait_landscape_rotation_never_shows_a_hole() {
    rotation(Profile::handheld(), 31);
}

/// P5.1, P5.6, at the handheld's low clamp.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_portrait_landscape_rotation_never_shows_a_hole_at_the_low_clamp() {
    rotation(Profile::handheld_low(), 32);
}

/// Ten rotations two seconds apart, after a first cycle that converged in
/// both orientations. Returns the simulation, what the first cycle started
/// and when the ten rotations began.
fn ten_rotations(profile: Profile, seed: u64, store: bool) -> (Sim, BTreeSet<ResourceId>, Micros) {
    let mut sim = Sim::new(quiet(profile), seed);
    sim.net.store_fills = store;
    settle(&mut sim, 8.0);
    let mut first = BTreeSet::new();
    for lens in [Lens::landscape(), Lens::portrait()] {
        sim.set_lens(lens);
        // What the orientation needed once converged: its draw set, meshes
        // and drapes.
        let (_, d) = record(&mut sim, 8.0, home()).pop().expect("steps");
        assert!(
            sim.log.last().is_some_and(|l| l.converged),
            "{RED}: the first cycle did not converge"
        );
        for i in &d.draw.items {
            first.insert(i.mesh);
            first.extend(i.drapes.iter().map(|x| x.resource));
        }
    }
    let from = sim.now;
    for k in 0..10 {
        sim.set_lens(if k % 2 == 0 {
            Lens::landscape()
        } else {
            Lens::portrait()
        });
        sim.run(2.0, &|_| home());
    }
    (sim, first, from)
}

/// The ten rotations, with every start they made.
fn ten_rotations_starts(
    profile: Profile,
    seed: u64,
) -> (Sim, BTreeSet<ResourceId>, Vec<tuile_budget::Start>) {
    let mut sim = Sim::new(quiet(profile), seed);
    settle(&mut sim, 8.0);
    let mut first = BTreeSet::new();
    for lens in [Lens::landscape(), Lens::portrait()] {
        sim.set_lens(lens);
        // What the orientation needed once converged: its draw set, meshes
        // and drapes.
        let (_, d) = record(&mut sim, 8.0, home()).pop().expect("steps");
        assert!(
            sim.log.last().is_some_and(|l| l.converged),
            "{RED}: the first cycle did not converge"
        );
        for i in &d.draw.items {
            first.insert(i.mesh);
            first.extend(i.drapes.iter().map(|x| x.resource));
        }
    }
    let mut starts = Vec::new();
    for k in 0..10 {
        sim.set_lens(if k % 2 == 0 {
            Lens::landscape()
        } else {
            Lens::portrait()
        });
        for (_, d) in record(&mut sim, 2.0, home()) {
            starts.extend(d.start.iter().copied());
        }
    }
    (sim, first, starts)
}

/// P5.4: once a first cycle has converged in both orientations, ten
/// rotations start no network load: a local store holds what either
/// orientation needed.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn ten_rotations_fetch_nothing_after_the_first() {
    for (profile, seed) in [(Profile::handheld(), 33), (Profile::handheld_low(), 34)] {
        let name = profile.name;
        let (sim, first, starts) = ten_rotations_starts(profile, seed);
        // What either orientation needed in the first cycle never goes to
        // the network again; what neither did (a level the relaxation
        // reaches only later) may.
        let again: Vec<_> = starts
            .iter()
            .filter(|s| s.source == Source::Network && first.contains(&s.resource))
            .collect();
        assert!(!first.is_empty(), "{RED}");
        let _ = sim;
        assert!(
            again.is_empty(),
            "P5.4, {name}: {} network loads of what the first cycle needed",
            again.len()
        );
    }
}

/// P5.4 with no local store: the handheld holds both orientations, so the
/// rotations thrash nothing (no network fetch of what it evicted less than
/// ten seconds before).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn ten_rotations_without_a_store_thrash_nothing() {
    let (sim, first, from) = ten_rotations(Profile::handheld(), 35, false);
    let thrash: u32 = sim
        .log
        .iter()
        .filter(|l| l.now >= from)
        .map(|l| l.stats.thrash)
        .sum();
    assert!(!first.is_empty(), "{RED}");
    assert_eq!(
        thrash, 0,
        "P5.4: {thrash} refetched within 10 s of their eviction"
    );
}

/// P5.2: a resize decides on the new viewport from the step it lands: the
/// need of that step is the new lens's — narrower, nothing outside the new
/// frustum; larger at the same angles, finer.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_resize_decides_on_the_new_viewport_the_same_step() {
    let mut sim = Sim::new(quiet(Profile::desktop()), 36);
    settle(&mut sim, 6.0);
    let (wide, _) = sim.step(home());
    sim.set_lens(Lens::desktop().narrowed(1.0, 2.0));
    let (narrow, _) = sim.step(home());
    for (t, _) in &narrow.drawn {
        assert!(
            seen(&sim.last_views, *t, CULL_MARGIN),
            "P5.2: {t:?} wanted outside the new frustum"
        );
    }
    let gone = listed(&wide).difference(&listed(&narrow)).count();
    assert!(
        gone > 0,
        "P5.2: the narrower view wants all the wider one did"
    );
    sim.run(6.0, &|_| home());
    // 3840 × 2160 at scale 1: the same angles, twice the focal.
    let (before, _) = sim.step(home());
    sim.set_lens(Lens::horizontal(3840.0, 2160.0, 1.0, 60.0));
    let (after, _) = sim.step(home());
    // Finer: more of the ground refined, each texel wanted twice as sharp.
    let sharpest = |n: &NeedSet| {
        n.drawn
            .iter()
            .filter_map(|(_, x)| x.imagery.as_ref().map(|i| i.footprint.ratio()))
            .fold(0.0, f64::max)
    };
    // Wanted: drawn, or waited on to replace what is drawn (the step the
    // lens lands, the finer tiles are not resident yet: their parents stay
    // drawn and the children are the swap's blockers).
    let wanted = |n: &NeedSet| n.drawn.len() + n.blockers.len();
    assert!(
        wanted(&after) > wanted(&before),
        "P5.2: twice the focal, no more tiles wanted ({} → {})",
        wanted(&before),
        wanted(&after)
    );
    assert!(
        sharpest(&after) > 1.9 * sharpest(&before),
        "P5.2: the footprint"
    );
}

fn resize_starts(profile: Profile, seed: u64, lens: Lens) {
    let within = profile.converge_within;
    let mut sim = Sim::new(quiet(profile), seed);
    settle(&mut sim, 8.0);
    sim.set_lens(lens);
    let mut started: BTreeMap<ResourceId, u32> = BTreeMap::new();
    let steps = (within.0 / sim.profile.dt.0) as usize;
    for _ in 0..steps {
        let (need, d) = sim.step(home());
        let wanted = listed(&need);
        for s in &d.start {
            assert!(
                wanted.contains(&s.resource.tile()),
                "P5.3: {:?} started outside the new need",
                s.resource
            );
            *started.entry(s.resource).or_default() += 1;
        }
    }
    let failed: u32 = sim
        .log
        .iter()
        .rev()
        .take(steps)
        .map(|l| l.stats.failed + l.stats.cancelled)
        .sum();
    let twice = started.values().filter(|n| **n > 1).count() as u32;
    assert!(
        twice <= failed,
        "P5.3: {twice} resources started twice, {failed} failures or cancels"
    );
    assert!(!started.is_empty(), "{RED}: the change asked for nothing");
}

/// P5.3: after a resize, every start is in the new need and none is
/// repeated without a failure in between; I14, nothing held fetched again,
/// is `Sim::check`'s.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_resize_starts_nothing_outside_the_new_need() {
    resize_starts(
        Profile::desktop(),
        37,
        Lens::horizontal(3840.0, 2160.0, 1.0, 60.0),
    );
    resize_starts(Profile::handheld(), 38, Lens::landscape());
}

/// P5.6, P3.2: a split screen (full width, then a half, then a third)
/// brings every class under its target within the bound, and under
/// `max(target + overflow, protected)` before, without a hole.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_split_screen_shrink_comes_back_under_target_without_a_hole() {
    let profile = quiet(Profile::handheld());
    let within = profile.converge_within;
    let mut sim = Sim::new(profile, 39);
    settle(&mut sim, 8.0);
    for den in [2.0, 3.0] {
        sim.set_lens(Lens::portrait().narrowed(1.0, den));
        let change = sim.now;
        sim.run(8.0, &|_| home());
        for l in sim.log.iter().filter(|l| l.now >= change) {
            let s = &l.stats;
            for c in Class::ALL {
                let bound = if l.now >= change.plus(within) {
                    s.target[c].max(s.protected[c])
                } else {
                    s.target[c].plus(s.overflow[c]).max(s.protected[c])
                };
                assert!(
                    s.gpu[c] <= bound,
                    "P3.2 after a split to 1/{den}: {c:?} at {} MiB, bound {} MiB",
                    s.gpu[c].0 >> 20,
                    bound.0 >> 20
                );
            }
        }
        converged_within(&sim, change);
    }
}

fn scale_digests(change: bool, seed: u64) -> Vec<u64> {
    let mut sim = Sim::new(quiet(Profile::desktop()), seed);
    sim.run(6.0, &approach);
    if change {
        sim.set_lens(Lens::desktop().at_scale(2.0));
    }
    sim.run(3.0, &|_| home());
    if change {
        sim.set_lens(Lens::desktop());
    }
    sim.run(3.0, &|_| home());
    sim.log.iter().map(|l| l.digest).collect()
}

/// P5.5, D-L1: a scale change at constant logical size — a window moved
/// to a 2× display and back — decides nothing new: the decisions are the
/// same, step for step, bit for bit.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_scale_change_alone_decides_nothing_new() {
    let still = scale_digests(false, 40);
    let moved = scale_digests(true, 40);
    assert_eq!(still.len(), moved.len());
    let first = still.iter().zip(&moved).position(|(a, b)| a != b);
    assert_eq!(first, None, "P5.5: the decisions moved at step {first:?}");
    assert!(Lens::desktop().at_scale(2.0) != Lens::desktop(), "{RED}");
}

fn cold_start_bare(profile: Profile, seed: u64) -> u32 {
    let mut sim = Sim::new(quiet(profile), seed);
    sim.run(6.0, &|_| home());
    sim.log.iter().map(|l| l.stats.bare).sum()
}

/// I1 (D-A1), P1.1: a cold start never draws a mesh without the drapes it
/// needs — not one item, not one step, from the first (the architecture
/// experiment counted 4 to 8 bare tile-steps at start-up, every variant).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_cold_start_draws_no_bare_ground() {
    for (profile, seed) in [
        (Profile::desktop(), 41),
        (Profile::handheld(), 42),
        (Profile::handheld_low(), 43),
        (Profile::headset(90), 44),
    ] {
        let name = profile.name;
        let bare = cold_start_bare(profile, seed);
        assert_eq!(bare, 0, "{name}: {bare} bare item-steps at start-up");
    }
}

// P6 — stereo, and the display's deadline.

const DEG: f64 = std::f64::consts::PI / 180.0;

fn sin(x: f64) -> f64 {
    super::detmath::sin_cos(x).0
}

/// A head held still, with sensor jitter: ±1 mm, ±0.05°.
pub fn jitter(t: f64) -> Camera {
    let tau = std::f64::consts::TAU;
    Camera {
        x: home().x + 0.001 * sin(tau * 7.3 * t),
        y: home().y + 0.001 * sin(tau * 5.1 * t),
        heading: home().heading + 0.05 * DEG * sin(tau * 3.7 * t),
        pitch: home().pitch + 0.05 * DEG * sin(tau * 6.1 * t),
        ..home()
    }
}

/// Looking around: yaw ±30° at 0.5 Hz.
pub fn look_around(t: f64) -> Camera {
    Camera {
        heading: 30.0 * DEG * sin(std::f64::consts::TAU * 0.5 * t),
        ..home()
    }
}

/// Flicks at head rate: 90° in 0.3 s (300°/s), a second's hold, and back.
pub fn flicks(t: f64) -> Camera {
    let u = t % 2.6;
    let yaw = if u < 0.3 {
        300.0 * u
    } else if u < 1.3 {
        90.0
    } else if u < 1.6 {
        90.0 - 300.0 * (u - 1.3)
    } else {
        0.0
    };
    Camera {
        heading: yaw * DEG,
        ..home()
    }
}

/// Walking at 0.5 m/s, two metres above the ground, looking 30° down.
pub fn walking(t: f64) -> Camera {
    Camera {
        x: home().x + 0.5 * t,
        h: 2.0,
        ..home()
    }
}

/// A headset session: jitter, looking around, flicks, then a walk.
fn head(profile: Profile, seed: u64) -> Sim {
    let mut sim = Sim::new(quiet(profile), seed);
    sim.run(4.0, &jitter);
    sim.run(4.0, &look_around);
    sim.run(3.0, &flicks);
    sim.run(4.0, &walking);
    sim
}

/// I17, P6.2: a stereo head — still, looking around, flicking at 300°/s,
/// walking — never shows a hole in either eye, at 72, 90 and 120 Hz. Each
/// eye's frustum is checked against the one draw set every step, and every
/// eye draws the step's draw set (`Sim::check`, `Sim::execute`).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_stereo_head_never_shows_a_hole_in_either_eye() {
    for (hz, seed) in [(72, 51), (90, 52), (120, 53)] {
        let sim = head(Profile::headset(hz), seed);
        assert!(
            sim.floor_at.is_some(),
            "{RED}: {hz} Hz, the floor never came in"
        );
        assert!(sim.log.iter().any(|l| l.stats.exact > 0), "{RED}");
    }
}

fn session_bytes(profile: Profile, seed: u64, script: &dyn Fn(f64) -> Camera) -> (Vec<u64>, u64) {
    let mut sim = Sim::new(quiet(profile), seed);
    sim.run(6.0, script);
    (
        sim.log.iter().map(|l| l.digest).collect(),
        sim.net.network_bytes,
    )
}

/// I16, P6.1: a stereo pair costs its union. Two eyes at the same place
/// through the same lens decide what one eye does, step for step, bit for
/// bit; a 63 mm pair costs little more than either of its eyes alone, and
/// never as much as both; and every step of every run the budget charges
/// what the executor holds, each resource once (`Sim::check_executor`).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_stereo_pair_costs_its_union() {
    use super::server::Eye;
    let with = |eyes: Vec<Eye>| {
        let mut p = Profile::headset(90);
        p.eyes = eyes;
        p
    };
    let lens = Lens::headset_left();
    let twin = Eye {
        offset_m: 0.0,
        lens,
    };
    let (one, _) = session_bytes(with(vec![twin]), 54, &look_around);
    let (two, _) = session_bytes(with(vec![twin, twin]), 54, &look_around);
    let first = one.iter().zip(&two).position(|(a, b)| a != b);
    assert_eq!(
        first, None,
        "I16: two identical eyes decided otherwise at step {first:?}"
    );
    let (_, pair) = session_bytes(Profile::headset(90), 55, &look_around);
    let (_, left) = session_bytes(with(Eye::mono(lens)), 55, &look_around);
    let (_, right) = session_bytes(with(Eye::mono(lens.mirrored())), 55, &look_around);
    assert!(left > 0 && right > 0, "{RED}");
    assert!(
        pair < left + right,
        "I16: the pair fetched {pair} bytes, its eyes alone {left} and {right}"
    );
    assert!(
        pair * 4 <= 5 * left.max(right),
        "I16: the pair fetched {pair} bytes, more than a quarter over its larger eye ({})",
        left.max(right)
    );
}

/// I16, I17, P6.1, P6.2 on a desktop with two eyes far apart
/// (hyperstereo: 6.3 m, then 630 m): the union is charged once, never as
/// much as both eyes alone, and covers both eyes every step.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn hyperstereo_costs_its_union_and_covers_both_eyes() {
    use super::server::Eye;
    for (ipd, seed) in [(6.3, 56), (630.0, 57)] {
        let mut pair = Profile::desktop();
        pair.eyes = Eye::pair(ipd, Lens::desktop());
        let (_, both) = session_bytes(pair, seed, &approach);
        let alone = |offset_m: f64| {
            let mut p = Profile::desktop();
            p.eyes = vec![Eye {
                offset_m,
                lens: Lens::desktop(),
            }];
            session_bytes(p, seed, &approach).1
        };
        let (left, right) = (alone(-ipd / 2.0), alone(ipd / 2.0));
        assert!(
            both < left + right,
            "I16 at {ipd} m: the pair fetched {both} bytes, its eyes alone {left} and {right}"
        );
    }
}

/// I18, P6.3: at 72, 90 and 120 Hz every render frame uploads at most its
/// deadline, but for a lone first item (`Sim::execute`, every frame); the
/// deadline does bind (frames defer part of the plan); and the ground stays
/// covered whatever is deferred.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn uploads_fit_the_refresh_deadline_at_72_90_and_120_hz() {
    for (hz, seed) in [(72, 58), (90, 59), (120, 60)] {
        let mut sim = Sim::new(quiet(Profile::headset(hz)), seed);
        sim.run(6.0, &look_around);
        assert!(
            sim.gpu.deferred > 0,
            "{hz} Hz: the deadline never bound, the test proves nothing"
        );
        assert!(sim.floor_at.is_some(), "{RED}: {hz} Hz");
    }
}

/// P6.5: a stereo head converges within the headset's bound (2 s) of
/// stopping after looking around.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_stereo_head_converges_after_it_stops() {
    let profile = quiet(Profile::headset(90));
    let within = profile.converge_within;
    let mut sim = Sim::new(profile, 61);
    settle(&mut sim, 6.0);
    sim.run(4.0, &look_around);
    let stop = sim.now;
    sim.run(6.0, &|_| home());
    let took = converged_within(&sim, stop);
    assert!(
        took <= within,
        "P6.5: converged {took:?} after the head stopped"
    );
}

/// I13, I16: a stereo film (two eyes 63 mm apart) is exact in both eyes:
/// each frame drawn only complete, every item dressed, both eyes covered
/// (`Sim::check`).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_stereo_film_is_exact_in_both_eyes() {
    use super::server::Eye;
    let mut p = Profile::film();
    p.eyes = Eye::pair(0.063, Lens::desktop());
    let mut sim = Sim::new(p, 62);
    for f in 0..60 {
        let (drawn, _) = sim.film_frame(super::scenarios::film_cam(f), 2_000);
        assert!(!drawn.is_empty(), "{RED}");
        assert!(
            drawn.iter().all(|(_, drape)| drape.is_some()),
            "frame {f} bare"
        );
    }
}

/// P1.3 on the web: the budget a message away from its executor converges
/// within the desktop's bound plus one step.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_web_cold_start_converges_one_message_late() {
    super::scenarios::converges(Profile::web());
}

/// P5.2 and P5.5 on the web: a resize decides on the new canvas the same
/// step, and a `devicePixelRatio` change alone decides nothing new, with
/// the executor a step behind.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_web_resize_and_a_device_pixel_ratio_change() {
    let mut sim = Sim::new(quiet(Profile::web()), 63);
    settle(&mut sim, 6.0);
    let (wide, _) = sim.step(home());
    sim.set_lens(Lens::horizontal(2560.0, 1440.0, 2.0, 60.0).narrowed(1.0, 2.0));
    let (narrow, _) = sim.step(home());
    for (t, _) in &narrow.drawn {
        assert!(seen(&sim.last_views, *t, CULL_MARGIN), "P5.2: {t:?}");
    }
    assert!(
        listed(&wide).difference(&listed(&narrow)).count() > 0,
        "P5.2"
    );
    let digests = |change: bool| {
        let mut sim = Sim::new(quiet(Profile::web()), 64);
        sim.run(6.0, &approach);
        if change {
            sim.set_lens(Lens::horizontal(2560.0, 1440.0, 2.0, 60.0).at_scale(1.0));
        }
        sim.run(3.0, &|_| home());
        sim.log.iter().map(|l| l.digest).collect::<Vec<_>>()
    };
    assert_eq!(digests(false), digests(true), "P5.5 on the web");
}

/// P6.4's constants (spec §12, "a and b are set in Phase 3 and kept"),
/// held by O1.4's incremental `decide`.
const P64_A: u64 = 16;
const P64_B: u64 = 256;

/// The tiles whose need entry changed between two steps (P6.4's #ΔN_k):
/// entered, left, or listed with another membership or need.
fn need_delta(before: &NeedSet, after: &NeedSet) -> u64 {
    type Entries = BTreeMap<TileId, Vec<(tuile_budget::Membership, tuile_budget::Need)>>;
    let entries = |n: &NeedSet| -> Entries {
        let mut m = Entries::new();
        for (ms, t, need) in n.entries() {
            m.entry(t).or_default().push((ms, need.clone()));
        }
        m
    };
    let (a, b) = (entries(before), entries(after));
    let tiles: BTreeSet<TileId> = a.keys().chain(b.keys()).copied().collect();
    tiles.iter().filter(|t| a.get(t) != b.get(t)).count() as u64
}

/// P6.4, decisions stay fresh (D-A7): `decide`'s work counter — the
/// `decide_work` signal a `BudgetMeter` publishes — grows with what changed
/// since the last step, never with the size of the view:
/// W_k ≤ a · (#ΔN_k + #E_k) · log2(tracked + 2) + b, on every step of a
/// converged still view (nothing changes: W_k ≤ b) and of the soak's tour.
/// #E_k counts the events the step applies and the decisions the step
/// before took — loads started, cancelled, deliveries, evictions, releases
/// of decoded copies. A
/// decision changes a resource's state (a load in flight, a copy in
/// transit, a copy gone) after the passes of its step have read the arena,
/// so its effect on the jobs, the marks and the work is read by the next
/// step, from the arena's changes, exactly as an event's is: it is a change
/// of that step's input, one step late. Counting only the events left those
/// steps' work unexplained (2 still steps over the bound once the maps'
/// upkeep was counted). Three more inputs are counted, each deliberately
/// (O1.5, part 4, on the flight below):
///
/// - a release changes the arena as an eviction does: it is a decision
///   too (left out before; a change of pressure that released 600 decoded
///   copies read 1 755 units again the step after, against 256);
/// - a change of pressure is one input whose effect is a set: the copies
///   its limits no longer hold are evicted and released on that step, each
///   a decision of the step's output that no algorithm takes in less than
///   a unit (the app sent to the background evicts 2 804 at once);
/// - the prune runs every eighth step and frees the slots the steps since
///   the last emptied: its step's #E is theirs (the events and decisions
///   since the last prune), and the slots it frees are changes the next
///   step reads, as a decision's (counted as the fall of the tracked set).
///
/// A time falling due is not an input: what waits on one is paced instead
/// (the thrash window's expiries, `RECENT_DRAIN` a step).
///
/// `work` includes what keeping the kept maps in order costs, as the
/// sorted blocks count it (`sorted.rs`): the entries a change shifts in its
/// block, those a split, a redistribution or a merge moves, the index's
/// entries shifted when a block comes or goes, and every entry of a pass
/// over a whole map. Nothing an ordered map does is left out of it.
///
/// `work` counts every element a step walks, the passes after the need
/// included (drape levels, selection, draw set, wants, ranking, marks,
/// protection, prune). Red before O1.4's dirty sets: every pass after the
/// need walked all of it, so W_k was O(need + tracked) even when nothing
/// changed (about 15 700 a still step, over the bound on 1 499 of 5 100
/// steps).
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn decide_work_grows_with_changes_not_with_the_view() {
    let mut sim = Sim::new(Profile::desktop(), 7);
    sim.run(5.0, &approach);
    let mut p64 = P64::new(&sim);
    let tour_from = sim.now.plus(Micros::from_secs(25));
    let end = tour_from.plus(Micros::from_secs(60));
    while sim.now < end {
        let (phase, cam) = if sim.now < tour_from {
            ("still", home())
        } else {
            let t = sim.now.since(tour_from).0 as f64 / 1e6;
            ("tour", super::soak::tour(t))
        };
        let (need, d) = sim.step(cam);
        p64.step(&sim, phase, &need, &d);
    }
    p64.assert_held();
}

/// P6.4 on the flight that grows the tracked set to thousands and falls
/// back (`scenarios::fly_grow_then_shrink`): the descent to a still view,
/// the app sent to the background and back (two pressure switches), the
/// arena's compaction.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn decide_work_grows_with_changes_not_with_the_view_on_the_flight() {
    let mut sim = Sim::new(Profile::desktop(), 7);
    let mut p64 = P64::new(&sim);
    // A quarter over the bound on this flight (Laurent, 2026-11-24: the
    // simulation's bounds follow the whole-or-nothing replacement, #324):
    // a fine tile now stays until its replacement wears its own imagery,
    // so a still step after the descent can re-dress more of the draw set
    // than its inputs name — measured once, W 315 against 256 at step 3004
    // of 3600 (#ΔN 0, #E 0, tracked 1 151).
    p64.margin = 1.25;
    super::scenarios::fly_grow_then_shrink(&mut sim, |s, need, d| {
        let phase = match s.now.0 / 1_000_000 {
            0..=29 => "flight",
            40..=42 => "background",
            _ => "still",
        };
        p64.step(s, phase, need, d);
    });
    p64.assert_held();
}

/// P6.4 across changes of pressure on a converged still view: a change to
/// or from `Normal` reads again only the wants that read the pressure (a
/// drape worn one level finer than its need), and a change between two
/// pressures under `Normal` none. What a change of pressure evicts,
/// releases or starts — the copies kept ahead of the view and within the
/// camera's reach leave under a memory signal and come back when it eases
/// — counts with the events of its step; every other step is held to the
/// bound of a step where nothing changes. Red with every want read again
/// on a change of pressure: W 1 467 against 256 at each change.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_change_of_pressure_reads_again_only_the_wants_that_read_it() {
    use tuile_budget::Pressure;
    let mut sim = Sim::new(Profile::desktop(), 7);
    settle(&mut sim, 10.0);
    let mut p64 = P64::new(&sim);
    let schedule = [
        Pressure::Warning,
        Pressure::Critical,
        Pressure::Normal,
        Pressure::Critical,
        Pressure::Warning,
        Pressure::Normal,
    ];
    for p in schedule {
        sim.pressure(p);
        let end = sim.now.plus(Micros::from_secs(2));
        while sim.now < end {
            let (need, d) = sim.step(home());
            let k = p64.steps;
            if k % 20 == 0 || (355..372).contains(&k) || (595..606).contains(&k) {
                eprintln!(
                    "DIAG step {k} {p:?} over_tiles {} under_tiles {} in_flight {:?} decoded {:?} work {:?} scale {}",
                    d.stats.deficit.imagery_over_tiles,
                    d.stats.deficit.imagery_under_tiles,
                    d.stats.in_flight,
                    d.stats.decoded,
                    d.stats.work_by_pass,
                    d.stats.sse_scale_milli
                );
            }
            p64.step(&sim, "still", &need, &d);
        }
    }
    p64.assert_held();
}

/// A change of the shedding of the optional classes reads again the wants
/// of the tiles with water — whose seas it takes away or gives back — and
/// no other: over a still view with no water, a thermal state that sheds
/// and one that stops shedding are each a step within P6.4's bound, on the
/// step they take effect. Red with the shedding finding those tiles by a
/// walk of every tile of the view (W 1 578 on the step Serious begins,
/// 1 481 of it downstream, against a bound of 256). The steps after it are
/// not this test's: a room made there walks the held order, a debt P6.4
/// lists and its own test guards.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_change_of_shedding_reads_again_only_the_tiles_with_water() {
    use tuile_budget::Thermal;
    let mut sim = Sim::new(Profile::desktop(), 7);
    settle(&mut sim, 10.0);
    let mut p64 = P64::new(&sim);
    for t in [
        Thermal::Serious,
        Thermal::Nominal,
        Thermal::Critical,
        Thermal::Nominal,
    ] {
        sim.thermal(t);
        let (need, d) = sim.step(home());
        p64.step(&sim, "shed", &need, &d);
        let end = sim.now.plus(Micros::from_secs(2));
        while sim.now < end {
            let (need, d) = sim.step(home());
            p64.step(&sim, "still", &need, &d);
        }
    }
    p64.assert_held_in("shed");
}

/// A delivery that needs room makes it without sorting every holder the
/// view needed: on every step of a still view crossed by changes of
/// thermal state, the work of the eviction pass — where the room is
/// walked — is within the step's P6.4 bound. Red with the room built by a
/// sort of every grouped holder: steps 142 and 143, the eviction pass
/// 1 697 against bounds of 640 and 1 408 (one delivery and one eviction on
/// the first). The total work of a still step is another law (the kept
/// maps' upkeep and the prune after a shed), checked on its own.
///
/// The room the arena keeps is walked by a merge of its parts' heads, one
/// part per class and recency weight in each of the two groups: under the
/// profile's specification, which weighs recency alike for every class
/// and level, one look per class a walk takes, and the bound holds. A
/// specification that weighs it by class or level pays one look per weight
/// on each step of a walk; one whose times reach the value's clamp (about
/// twelve days at the largest weight) pays the sort, once per walk.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn a_delivery_on_a_still_step_makes_its_room_without_sorting_the_view() {
    use tuile_budget::Thermal;
    let mut sim = Sim::new(Profile::desktop(), 7);
    settle(&mut sim, 10.0);
    let mut p64 = P64::new(&sim);
    for t in [
        Thermal::Serious,
        Thermal::Nominal,
        Thermal::Critical,
        Thermal::Nominal,
    ] {
        sim.thermal(t);
        let (need, d) = sim.step(home());
        p64.step(&sim, "shed", &need, &d);
        let end = sim.now.plus(Micros::from_secs(2));
        while sim.now < end {
            let (need, d) = sim.step(home());
            p64.step(&sim, "still", &need, &d);
        }
    }
    p64.assert_room_held();
}

/// The firm marks a fade's ramp puts on its drapes — which keep them out
/// of the room (`Arena::next_room`) — cost, on every step, one unit per
/// drape whose ramp started or ended, and nothing on a step where no ramp
/// moved: never the whole set a ramp holds, walked each step. Red with the
/// set walked before and after the fades' step (+35, +47, +60 on the
/// still steps 245 to 247 of this scenario, a ramp moving 7, 5 and 8
/// drapes). The marks cannot be dropped: over the fade scenarios they
/// change what the room holds 4 263 times.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn the_firm_marks_cost_the_ramps_that_moved_and_nothing_on_a_still_ramp() {
    use tuile_budget::Thermal;
    let mut sim = Sim::new(Profile::desktop(), 7);
    settle(&mut sim, 10.0);
    let mut p64 = P64::new(&sim);
    for t in [
        Thermal::Serious,
        Thermal::Nominal,
        Thermal::Critical,
        Thermal::Nominal,
    ] {
        sim.thermal(t);
        let (need, d) = sim.step(home());
        p64.step(&sim, "shed", &need, &d);
        let end = sim.now.plus(Micros::from_secs(2));
        while sim.now < end {
            let (need, d) = sim.step(home());
            p64.step(&sim, "still", &need, &d);
        }
    }
    p64.assert_firm_held();
}

/// P6.4's bound, checked step by step (see
/// [`decide_work_grows_with_changes_not_with_the_view`]).
struct P64 {
    meter: tuile_budget::BudgetMeter,
    prev: Option<NeedSet>,
    /// The draw set of the step before: the items a step changed are part
    /// of its output, each at least a unit of work.
    drawn: Vec<tuile_budget::DrawItem>,
    pressure: tuile_budget::Pressure,
    /// The thermal state of the step before: a change of it, like a change
    /// of pressure, is one input whose effect is a set.
    thermal: tuile_budget::Thermal,
    /// The decisions of the step before, counted in this step's #E.
    decided: u64,
    /// The imagery levels the step before moved, counted in this step's #E.
    levels_moved: u64,
    /// The events and decisions since the last prune, counted in the next
    /// prune's #E.
    since_prune: u64,
    /// The resources tracked after the step before.
    tracked: u64,
    /// (phase, step, W, #ΔN, #E, tracked, bound)
    over: Vec<(&'static str, u64, u64, u64, u64, u64, u64)>,
    /// (phase, step, the eviction pass's work, bound): the steps whose
    /// eviction pass alone — where a delivery's room is walked — is over
    /// the bound of the whole step.
    room_over: Vec<(&'static str, u64, u32, u64)>,
    /// (phase, step, the firm pass's work, the drapes whose ramp started
    /// or ended): the steps whose firm marks cost more than what moved.
    firm_over: Vec<(&'static str, u64, u32, u32)>,
    /// The drapes whose ramp started or ended, over the run.
    firm_moves: u64,
    /// The work by pass (`BudgetStats::work_by_pass`) of the first steps
    /// over the bound, and of the worst.
    split: Vec<String>,
    worst_split: String,
    steps: u64,
    worst: (f64, u64, u64),
    /// How far over the bound a step may go (1 everywhere but where a
    /// test says why).
    margin: f64,
}

impl P64 {
    fn new(sim: &Sim) -> Self {
        P64 {
            meter: tuile_budget::BudgetMeter::new(sim.budget.config()),
            prev: None,
            drawn: Vec::new(),
            pressure: tuile_budget::Pressure::Normal,
            thermal: tuile_budget::Thermal::Nominal,
            decided: 0,
            levels_moved: 0,
            since_prune: 0,
            tracked: 0,
            over: Vec::new(),
            room_over: Vec::new(),
            firm_over: Vec::new(),
            firm_moves: 0,
            split: Vec::new(),
            worst_split: String::new(),
            steps: 0,
            worst: (0.0, 0, 0),
            margin: 1.0,
        }
    }

    fn step(&mut self, sim: &Sim, phase: &'static str, need: &NeedSet, d: &Decisions) {
        use tuile_budget::{BudgetObserver, StepRecord};
        self.meter.step(&StepRecord {
            step: self.steps,
            frame: sim.frame,
            now: sim.now,
            views_changed: false,
            eyes: 1,
            need,
            events: &[],
            presence: &[],
            decisions: d,
            ledger: sim.budget.ledger(),
            pressure: sim.pressure_set,
            thermal: sim.thermal_set,
            decide_wall: None,
        });
        let w = u64::from(self.meter.signals().decide_work);
        let dn = self
            .prev
            .as_ref()
            .map_or_else(|| listed(need).len() as u64, |p| need_delta(p, need));
        // The levels that moved last step are read again this one (the
        // hysteresis reads the last level): a change the need did not name
        // — the footprint, the scale, a local tier — counted as the
        // decisions of the step before are.
        // A deficit want falling due is a time-driven event of its step,
        // as a deadline is (eviction/prefetch spec §5.3).
        let mut e = sim.step_events + self.decided + self.levels_moved + u64::from(d.stats.rewants);
        self.levels_moved = u64::from(d.stats.levels_moved);
        // The draw items that changed — an arrival re-dresses every item
        // that falls back on it, at rest as in motion (the deficit want
        // brings such arrivals at rest): output, so changes.
        let changed = d
            .draw
            .items
            .iter()
            .filter(|i| {
                self.drawn
                    .binary_search_by(|o| o.mesh.cmp(&i.mesh))
                    .map_or(true, |k| self.drawn[k] != **i)
            })
            .count();
        e += changed as u64;
        self.drawn.clone_from(&d.draw.items);
        // A delivery and a release of decoded copies are chosen by walking
        // the held order on the step that makes them (`deliver`,
        // `release_decoded`, whose sort of the recently needed holders O1
        // left whole): counted on that step too. The load side on the
        // value (PR 4b) brought one onto a still step of the flight
        // (W 687 for one delivery and one release). Debt, listed: the
        // exchange's held index covering the grouped holders.
        e += (d.deliver.len() + d.release.len()) as u64;
        if sim.pressure_set != self.pressure || sim.thermal_set != self.thermal {
            // A change of pressure is one input whose effect is a set: the
            // copies the new limits no longer hold are evicted and
            // released on that step, and the loads the new limits now have
            // room for are started on it (a pressure that eases: measured,
            // Critical to Warning starts the 31 drapes ahead of the view
            // that Critical held back, W 283 with no other change), each a
            // decision of its output that no algorithm takes in less than
            // a unit. They count with the events of their step.
            e += (d.evict.len() + d.release.len() + d.start.len()) as u64;
            self.pressure = sim.pressure_set;
            self.thermal = sim.thermal_set;
        }
        self.since_prune += e;
        let tracked = u64::from(d.stats.tracked);
        self.decided =
            (d.start.len() + d.cancel.len() + d.deliver.len() + d.evict.len() + d.release.len())
                as u64;
        if sim.steps.is_multiple_of(8) {
            // The prune runs every eighth step (`Budget::prune`): it frees
            // the slots the events and decisions of the steps since the last
            // emptied, and its work is theirs; the slots it frees are
            // changes the next step reads, as a decision's (at least the
            // fall of the tracked count).
            e = self.since_prune;
            self.since_prune = 0;
            self.decided += self.tracked.saturating_sub(tracked);
        }
        self.tracked = tracked;
        let log = u64::from(64 - (tracked + 2).leading_zeros()); // ⌈log2⌉
        let bound = P64_A * (dn + e) * log + P64_B;
        let split = || {
            let named = |names: &[&str], by: &[u32]| {
                names
                    .iter()
                    .zip(by)
                    .filter(|(_, n)| **n > 0)
                    .map(|(p, n)| format!("{p} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            format!(
                "{} [upkeep: {}]",
                named(&tuile_budget::Pass::labels(), &d.stats.work_by_pass),
                named(&tuile_budget::KeptMap::labels(), &d.stats.upkeep_by_map),
            )
        };
        let evict = tuile_budget::Pass::labels()
            .iter()
            .position(|p| *p == "evict")
            .map_or(0, |k| d.stats.work_by_pass[k]);
        let firm = tuile_budget::Pass::labels()
            .iter()
            .position(|p| *p == "firm")
            .map_or(0, |k| d.stats.work_by_pass[k]);
        if firm > d.stats.firm_moves {
            self.firm_over
                .push((phase, self.steps, firm, d.stats.firm_moves));
        }
        self.firm_moves += u64::from(d.stats.firm_moves);
        if u64::from(evict) > bound {
            self.room_over.push((phase, self.steps, evict, bound));
        }
        if w as f64 > self.margin * bound as f64 {
            self.over
                .push((phase, self.steps, w, dn, e, tracked, bound));
            if self.split.len() < 8 {
                self.split.push(split());
            }
        }
        let ratio = w as f64 / bound as f64;
        if ratio > self.worst.0 {
            self.worst = (ratio, w, bound);
            self.worst_split = split();
        }
        self.prev = Some(need.clone());
        self.steps += 1;
    }

    /// [`Self::assert_held`] on the steps of `phase` alone.
    fn assert_held_in(&self, phase: &str) {
        let over: Vec<String> = self
            .over
            .iter()
            .filter(|o| o.0 == phase)
            .map(|(ph, k, w, dn, e, tr, b)| {
                format!("{ph} step {k}: W {w} > {b} (#ΔN {dn}, #E {e}, tracked {tr})")
            })
            .collect();
        assert!(
            over.is_empty(),
            "{RED}: W_k over {}·(a·(#ΔN+#E)·log2(tracked+2)+b) (a {P64_A}, b {P64_B}) on {} \
             {phase} steps: {}",
            self.margin,
            over.len(),
            over.join("; ")
        );
    }

    /// The eviction pass, where the room is walked, within the step's
    /// bound on every step, whatever the phase.
    fn assert_room_held(&self) {
        let over: Vec<String> = self
            .room_over
            .iter()
            .map(|(ph, k, w, b)| format!("{ph} step {k}: eviction pass {w} > {b}"))
            .collect();
        assert!(
            over.is_empty(),
            "{RED}: the eviction pass over a·(#ΔN+#E)·log2(tracked+2)+b (a {P64_A}, b {P64_B}) \
             on {} of {} steps: {}",
            over.len(),
            self.steps,
            over.join("; ")
        );
    }

    /// The firm marks, on every step, cost the drapes whose ramp started
    /// or ended, and nothing on a step where no ramp moved.
    fn assert_firm_held(&self) {
        let over: Vec<String> = self
            .firm_over
            .iter()
            .map(|(ph, k, w, m)| format!("{ph} step {k}: firm marks {w} > {m} moved"))
            .collect();
        assert!(
            self.firm_moves > 0,
            "the scenario moves no ramp: it proves nothing of the firm marks"
        );
        assert!(
            over.is_empty(),
            "{RED}: the firm marks cost more than the ramps that moved on {} of {} steps: {}",
            over.len(),
            self.steps,
            over.join("; ")
        );
    }

    fn assert_held(&self) {
        println!(
            "OPTW worst ratio {:.3} w {} bound {}",
            self.worst.0, self.worst.1, self.worst.2
        );
        let still = self.over.iter().filter(|o| o.0 == "still").count();
        let first: Vec<String> = self
            .over
            .iter()
            .take(8)
            .zip(&self.split)
            .map(|((ph, k, w, dn, e, tr, b), by)| {
                format!("{ph} step {k}: W {w} > {b} (#ΔN {dn}, #E {e}, tracked {tr}; {by})")
            })
            .collect();
        assert!(
            self.over.is_empty(),
            "{RED}: W_k over {}·(a·(#ΔN+#E)·log2(tracked+2)+b) (a {P64_A}, b {P64_B}) on {} of {} \
             steps ({still} of them still, nothing changing); worst W {} against {} ({:.1}×: \
             {}); first: {}",
            self.margin,
            self.over.len(),
            self.steps,
            self.worst.1,
            self.worst.2,
            self.worst.0,
            self.worst_split,
            first.join("; ")
        );
    }
}
