// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The coast: the procedural sea as a budgeted resource, over the sea's
//! edge of the world (`world::COAST_X`). The host draws the sea
//! (`Sim::coastal`): the need carries each tile's water, the budget orders
//! the seas of the drapes over it, the network answers an order at once
//! (it reads nothing) and the GPU acknowledges its estimate. Every step
//! checks the sea's invariants (`Sim::check_seas`); these scenarios add
//! what a run of them must show.

use tuile_budget::{Class, Decisions, Micros, Pressure, ResourceId, Source, Thermal};

use super::server::{Profile, Sim};
use super::world::{Camera, COAST_X};

/// A kilometre and a half inland, 2 km up, looking west out to sea and
/// 30° down: the shore under the eye, open water beyond.
fn shore() -> Camera {
    Camera {
        x: COAST_X + 1_500.0,
        y: 0.5 * super::world::SIDE,
        h: 2_000.0,
        heading: std::f64::consts::PI,
        pitch: 30f64.to_radians(),
    }
}

/// Along the coast, north, 100 m/s.
fn along(t: f64) -> Camera {
    Camera {
        y: shore().y + 100.0 * t,
        ..shore()
    }
}

fn coastal(profile: Profile) -> Sim {
    let mut sim = Sim::new(profile, 11);
    sim.coastal = true;
    sim
}

/// The seas a step started.
fn seas_started(d: &Decisions) -> usize {
    d.start
        .iter()
        .filter(|s| matches!(s.resource, ResourceId::Sea { .. }))
        .inspect(|s| {
            assert_eq!(s.source, Source::Derived, "a sea is derived");
            assert_eq!(s.class, Class::Sea);
        })
        .count()
}

/// The seas the step's draw set wears.
fn seas_worn(d: &Decisions) -> usize {
    d.draw
        .items
        .iter()
        .flat_map(|i| i.drapes.iter())
        .filter(|c| c.sea)
        .count()
}

/// Steps `secs` seconds of `script`, returning each step's decisions.
fn run(sim: &mut Sim, secs: f64, script: &dyn Fn(f64) -> Camera) -> Vec<Decisions> {
    let end = sim.now.0 as f64 / 1e6 + secs;
    let mut out = Vec::new();
    while (sim.now.0 as f64 / 1e6) < end {
        let t = sim.now.0 as f64 / 1e6;
        out.push(sim.step(script(t)).1);
    }
    out
}

/// **coastal-flight**: flying along the shore, the seas of the drapes over
/// the water are derived, worn and let go of as the view moves, every
/// step within the sea's invariants; the ground converges as it does
/// inland, seas or not.
#[test]
fn coastal_flight() {
    let mut sim = coastal(Profile::desktop());
    let ds = run(&mut sim, 12.0, &along);
    let started: usize = ds.iter().map(seas_started).sum();
    assert!(started > 0, "seas derived along the coast");
    let end = sim.now;
    let still = run(&mut sim, 6.0, &|_| along(12.0));
    assert!(seas_worn(still.last().unwrap()) > 0, "seas worn once still");
    assert!(sim.budget.ledger().gpu[Class::Sea].0 > 0);
    assert!(
        sim.converged_after(end).is_some(),
        "the view converges with its seas"
    );
}

/// **coastal-compressed**: the backward passes on a phone that encodes
/// its imagery on the GPU, whose run checks the ledger against a recount
/// of the slots every step (CB3): a sea's derivation in flight holds its
/// class's slot, and the recount counts it. Release only, like the other
/// compressed scenarios.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn coastal_compressed() {
    let mut sim = coastal(Profile::handheld_astc_gpu());
    let ds = run(&mut sim, 6.0, &backward);
    assert!(
        ds.iter().map(seas_started).sum::<usize>() > 0,
        "seas ordered"
    );
}

/// **coastal-pressure-ramp**: a memory warning, then a critical one, shed
/// every sea — none started, none worn from the first step under them —
/// and the sweep lets them go before any drape; back to normal, the seas
/// come back.
#[test]
fn coastal_pressure_ramp() {
    let mut sim = coastal(Profile::handheld());
    run(&mut sim, 10.0, &|_| shore());
    assert!(sim.budget.ledger().gpu[Class::Sea].0 > 0, "seas held");
    for p in [Pressure::Warning, Pressure::Critical] {
        sim.pressure(p);
        for d in run(&mut sim, 3.0, &|_| shore()) {
            assert_eq!((seas_started(&d), seas_worn(&d)), (0, 0), "{p:?}");
        }
    }
    sim.pressure(Pressure::Normal);
    let back = run(&mut sim, 10.0, &|_| shore());
    // Derived again: an order kept decoded through the strain is
    // delivered without being ordered again.
    let delivered = |d: &Decisions| {
        d.deliver
            .iter()
            .filter(|(r, _)| matches!(r, ResourceId::Sea { .. }))
            .count()
    };
    assert!(
        back.iter()
            .map(|d| seas_started(d) + delivered(d))
            .sum::<usize>()
            > 0,
        "derived again"
    );
    assert!(seas_worn(back.last().unwrap()) > 0, "and worn");
}

/// **coastal-thermal**: a hot device sheds every sea, a cool one brings
/// them back; the level of detail the heat coarsens is never relaxed for
/// a sea (I-S4, every step).
#[test]
fn coastal_thermal() {
    let mut sim = coastal(Profile::desktop());
    run(&mut sim, 8.0, &|_| shore());
    assert!(seas_worn(&sim.step(shore()).1) > 0, "worn when cool");
    for t in [Thermal::Serious, Thermal::Critical] {
        sim.thermal(t);
        for d in run(&mut sim, 3.0, &|_| shore()) {
            assert_eq!((seas_started(&d), seas_worn(&d)), (0, 0), "{t:?}");
        }
    }
    sim.thermal(Thermal::Nominal);
    let back = run(&mut sim, 10.0, &|_| shore());
    assert!(seas_worn(back.last().unwrap()) > 0, "worn again");
}

/// Backward over the coast, fast: from 20 km out at sea, 800 m up and
/// looking west, the camera flies east and up — 30 km and 8 km in two
/// seconds — over the shore and inland, and starts again, 22 passes.
fn backward(t: f64) -> Camera {
    let p = t % 2.0;
    Camera {
        x: COAST_X - 20_000.0 + 15_000.0 * p,
        h: 800.0 + 4_000.0 * p,
        ..shore()
    }
}

/// What a run of [`backward`] passes did with the seas.
#[derive(Debug, Default)]
struct Passes {
    /// Seas delivered: each a derivation on the GPU.
    derivations: u32,
    /// The distinct seas ordered.
    ordered: u32,
    /// The most times one sea was ordered, and derived.
    most_ordered: u32,
    most_derived: u32,
    /// The seas worn, summed over the steps: the sea the view shows.
    coverage: u64,
    /// The distinct seas ever worn.
    worn: u32,
    /// Orders swept from the decoded tier.
    swept: u32,
    /// Steps the optional classes were shed.
    shed: u32,
    /// Seas started at a candidate's urgency.
    candidates_started: u32,
}

/// `secs` of [`backward`] passes on `profile` with the network of `seed`.
fn passes(profile: Profile, seed: u64, secs: u64) -> Passes {
    use std::collections::{BTreeMap, BTreeSet};
    use tuile_budget::score::{Reason, Side};
    use tuile_budget::Urgency;
    let mut sim = Sim::new(profile, seed);
    sim.coastal = true;
    let mut out = Passes::default();
    let mut ordered: BTreeMap<ResourceId, u32> = BTreeMap::new();
    let mut derived: BTreeMap<ResourceId, u32> = BTreeMap::new();
    let mut worn: BTreeSet<ResourceId> = BTreeSet::new();
    while sim.now < Micros::from_secs(secs) {
        let t = sim.now.0 as f64 / 1e6;
        let d = sim.step(backward(t)).1;
        seas_started(&d);
        let b = &sim.budget;
        let seas = |r: &&ResourceId| matches!(r, ResourceId::Sea { .. });
        for r in d.start.iter().map(|s| &s.resource).filter(seas) {
            *ordered.entry(*r).or_default() += 1;
            if b.want_urgency(*r) == Some(Urgency::Candidate) {
                out.candidates_started += 1;
            }
        }
        for r in d.deliver.iter().map(|(r, _)| r).filter(seas) {
            *derived.entry(*r).or_default() += 1;
        }
        out.swept += d
            .scores
            .iter()
            .filter(|e| e.class == Class::Sea)
            .filter(|e| e.side == Side::Decoded && e.reason == Reason::Sweep)
            .count() as u32;
        out.shed += u32::from(b.sheds_optional());
        for c in d.draw.items.iter().flat_map(|i| i.drapes.iter()) {
            if let Some(sea) = c.worn_sea() {
                out.coverage += 1;
                worn.insert(sea);
            }
        }
    }
    out.derivations = derived.values().sum();
    out.ordered = ordered.len() as u32;
    out.most_ordered = ordered.values().max().copied().unwrap_or(0);
    out.most_derived = derived.values().max().copied().unwrap_or(0);
    out.worn = worn.len() as u32;
    out
}

/// The seeds the backward passes run on: one seed's numbers move by more
/// than a rule does (the small phone made 37, 42 and 43 seas ready within
/// 4 s on seeds 11, 12 and 13).
const PASS_SEEDS: [u64; 3] = [11, 12, 13];

/// The most derivations per sea ever worn the backward passes allow. The
/// measured worst is 5.3 (the desktop, seed 12); before a candidate's sea
/// stopped being preloaded the small viewer-sized phone reached 5.5.
const DERIVATIONS_PER_WORN: u32 = 6;

/// What every backward run guarantees: seas ordered and worn; no order
/// swept from the decoded tier; no sea ordered again and again; no
/// shedding with no strain; no candidate's sea started (`SeaPreload`'s
/// default); no more than [`DERIVATIONS_PER_WORN`] derivations per sea
/// worn.
fn assert_passes(name: &str, seed: u64, r: &Passes) {
    let at = format!("{name}, seed {seed}: {r:?}");
    assert!(r.ordered > 50 && r.worn > 0, "{at}: seas along the coast");
    assert_eq!(r.swept, 0, "{at}: an order swept from the decoded tier");
    assert!(r.most_ordered <= 2, "{at}: a sea ordered again and again");
    assert_eq!(r.shed, 0, "{at}: shed with no strain");
    assert_eq!(r.candidates_started, 0, "{at}: a candidate's sea started");
    assert!(
        r.derivations <= DERIVATIONS_PER_WORN * r.worn,
        "{at}: seas derived over and over"
    );
}

/// **coastal-backward-passes**: fast backward moves over the coast, the
/// device at rest (no memory signal, cool), on three seeds. The seas churn
/// less: an order waiting decoded for its room is never swept before it
/// is derived and ordered again (the order holds no decoded bytes); a sea
/// whose room was taken waits before it is delivered again
/// (`BudgetConfig::sea_yield`), rather than filling the room the next
/// step to be taken again; a candidate's sea is not derived ahead
/// (`BudgetConfig::sea_preload`). Nothing is shed ([`assert_passes`]).
/// And the view shows no less sea for it: the seas worn, summed over the
/// steps and the seeds, are no fewer than on main (8dbb8c8c, measured on
/// this scenario and these seeds). The handheld's bar was measured again
/// when a tile whose replacement is loading stopped fetching its own
/// level (its seas rode on that level for the time of the swap): 96 524
/// seas worn before, 92 731 after.
///
/// The bar was, until this measure, the seas ready within 4 s of their
/// order on seed 11 alone: the small phone's 38 on main moved to 42 and 43
/// on seeds 12 and 13, more than any rule moved it, and a sea preloaded
/// for a candidate counted ready though it was hardly ever worn.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn coastal_backward_passes() {
    const SECS: u64 = 44;
    // Main's seas worn summed over the steps, seeds 11, 12, 13.
    for (profile, main_coverage) in [
        (Profile::desktop(), [75_375, 67_387, 92_178]),
        (Profile::handheld(), [31_232, 29_663, 31_836]),
        (Profile::handheld_low(), [10_388, 12_152, 12_305]),
    ] {
        let name = profile.name;
        let mut coverage = 0;
        for seed in PASS_SEEDS {
            let r = passes(profile.clone(), seed, SECS);
            assert_passes(name, seed, &r);
            coverage += r.coverage;
        }
        let main: u64 = main_coverage.iter().sum();
        assert!(
            coverage >= main,
            "{name}: {coverage} seas worn over the steps, main {main}: the view shows less sea"
        );
    }
}

/// **coastal-backward-passes on a viewer-sized phone**: the same passes on
/// the phone the viewer sizes ([`Profile::handheld_viewer`]), whose pool
/// the drapes fill during the move as on a device: there, before a
/// candidate's sea stopped being preloaded, 343 derivations made 62 seas
/// worn on seed 11, and of 128 seas delivered at a candidate's urgency one
/// was ever worn. The guarantees of [`assert_passes`] hold on every seed.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release only: cargo test --release -p tuile-budget --test budget_sim"
)]
fn coastal_backward_passes_on_a_viewer_sized_phone() {
    for seed in PASS_SEEDS {
        let r = passes(Profile::handheld_viewer(), seed, 44);
        assert_passes("handheld-viewer", seed, &r);
    }
}

/// **coastal-backward-far**: backward passes farther and higher, 60 km
/// and 16 km in three seconds on the phone, 90 km and 24 km in two on the
/// small one: the drapes the camera leaves are evicted the step their seas
/// are delivered. A sea withdrawn with its drape the step it is delivered
/// is neither delivered nor planned — the executor checks every step that
/// it uploads nothing the budget does not count (I16) and nothing it was
/// not handed.
#[test]
fn coastal_backward_far() {
    for (profile, km, secs) in [
        (Profile::handheld(), 60.0, 3.0),
        (Profile::handheld_low(), 90.0, 2.0),
    ] {
        let mut sim = coastal(profile);
        let far = move |t: f64| {
            let p = (t % secs) / secs;
            Camera {
                x: COAST_X - 20_000.0 + km * 1_000.0 * p,
                h: 800.0 + km * 800.0 / 3.0 * p,
                ..shore()
            }
        };
        let ds = run(&mut sim, 30.0, &far);
        assert!(ds.iter().map(seas_started).sum::<usize>() > 0);
    }
}
