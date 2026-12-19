// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev
//! EXPERIMENT, local only: the three laws on a way back.

use super::scenarios::back_and_forth;
use super::server::*;
use tuile_budget::Micros;

fn row(name: &str, profile: Profile) {
    let mut sim = Sim::new(profile, 7);
    sim.run(16.0, &back_and_forth);
    let first = sim.net.network_bytes;
    let (u0, r0, p0) = (
        sim.net.diag_unwanted_bytes,
        sim.net.diag_refetched_bytes,
        sim.net.diag_partial_bytes,
    );
    let end = sim.now.plus(Micros::from_secs(32));
    let (mut under, mut holes, mut steps, mut back_under) = (0u64, 0u64, 0u64, 0u64);
    while sim.now < end {
        let t = sim.now.0 as f64 / 1e6;
        let (_, d) = sim.step(back_and_forth(t));
        let u = u64::from(d.stats.deficit.under_tiles());
        under += u;
        if ((t / 8.0).floor() as u64) % 2 == 1 {
            back_under += u;
        }
        if d.stats.lost > 0 || d.stats.bare > 0 {
            holes += 1;
        }
        steps += 1;
    }
    let returns = sim.net.network_bytes - first;
    println!(
        "OPT {:?} {name}: first {} MB returns {} MB ratio {:.3} unwanted first {} MB returns {} MB restarted-after-cancel first {} MB returns {} MB partial first {} MB returns {} MB for-nothing returns {} MB under-tile-steps {} back-under {} hole-steps {} steps {}",
        std::env::var("TUILE_EXP_OPTION").unwrap_or_else(|_| "A".into()),
        first >> 20, returns >> 20, returns as f64 / first.max(1) as f64,
        u0 >> 20, (sim.net.diag_unwanted_bytes - u0) >> 20,
        r0 >> 20, (sim.net.diag_refetched_bytes - r0) >> 20,
        p0 >> 20, (sim.net.diag_partial_bytes - p0) >> 20,
        ((sim.net.diag_unwanted_bytes - u0) + (sim.net.diag_partial_bytes - p0)) >> 20,
        under, back_under, holes, steps
    );
}

#[test]
#[ignore = "experiment, local only: prints its measures, asserts nothing"]
fn options_on_a_way_back() {
    row("desktop", Profile::desktop());
    row("handheld", Profile::handheld());
    row("handheld-low", Profile::handheld_low());
    row("web", Profile::web());
    row("headset-90", Profile::headset_90_astc());
}

/// EXPERIMENT, local only: why the drapes the present need wants are missing
/// on the way back, by cause, per step.
fn why(name: &str, profile: Profile) {
    use std::collections::{BTreeMap, BTreeSet};
    use tuile_budget::{Class, Urgency};
    let quota = profile.budget.max_in_flight[Class::Drape];
    let mut sim = Sim::new(profile, 7);
    let mut evicted: BTreeSet<tuile_budget::ResourceId> = BTreeSet::new();
    let mut evicted_back: BTreeSet<tuile_budget::ResourceId> = BTreeSet::new();
    let mut held: BTreeSet<tuile_budget::ResourceId> = BTreeSet::new();
    let mut causes: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut out_flight_steps = 0u64;
    let mut back_steps = 0u64;
    let (mut mesh_u, mut img_u, mut short_u) = (0u64, 0u64, 0u64);
    let mut waiting: BTreeMap<tuile_budget::ResourceId, Micros> = BTreeMap::new();
    let mut worst_wait = Micros::ZERO;
    let end = sim.now.plus(Micros::from_secs(48));
    while sim.now < end {
        let t = sim.now.0 as f64 / 1e6;
        let (_, d) = sim.step(back_and_forth(t));
        let back = t >= 16.0 && ((t / 8.0).floor() as u64) % 2 == 1;
        for r in &d.evict {
            if back {
                evicted_back.insert(*r);
            } else {
                evicted.insert(*r);
            }
        }
        for (r, _) in &d.deliver {
            held.insert(*r);
        }
        if !back {
            continue;
        }
        back_steps += 1;
        let df = &d.stats.deficit;
        mesh_u += u64::from(df.mesh_under_tiles);
        img_u += u64::from(df.imagery_under_tiles);
        short_u += u64::from(df.imagery_short_layers);
        let now = sim.now;
        let snap = sim.budget.snapshot();
        let mut still_waiting = BTreeSet::new();
        let out_of_need = snap
            .resources
            .iter()
            .filter(|x| x.class == Class::Drape && x.load.is_some() && x.urgency.is_none())
            .count() as u64;
        out_flight_steps += out_of_need;
        let flying = snap
            .resources
            .iter()
            .filter(|x| x.class == Class::Drape && x.load.is_some())
            .count() as u32;
        for x in &snap.resources {
            if x.class != Class::Drape || x.gpu.is_some() {
                continue;
            }
            let present = matches!(
                x.urgency,
                Some(Urgency::Floor | Urgency::Hole | Urgency::Blocker | Urgency::Drape)
            );
            if !present {
                continue;
            }
            let before = if evicted.contains(&x.id) || evicted_back.contains(&x.id) {
                "evicted before"
            } else if held.contains(&x.id) {
                "held before"
            } else {
                "never held"
            };
            let state = if x.load.is_some() {
                "loading"
            } else if x.transit.is_some() {
                "in transit"
            } else if x.cpu.is_some() {
                "decoded, not delivered"
            } else if flying >= quota && out_of_need > 0 {
                still_waiting.insert(x.id);
                let since = *waiting.entry(x.id).or_insert(now);
                worst_wait = worst_wait.max(now.since(since));
                "not started, slots full, some out of need"
            } else if flying >= quota {
                "not started, slots full of the need"
            } else {
                "not started, slots free"
            };
            let key: &'static str = Box::leak(format!("{state} / {before}").into_boxed_str());
            *causes.entry(key).or_default() += 1;
        }
        waiting.retain(|r, _| still_waiting.contains(r));
    }
    println!(
        "WHY {:?} {name}: back steps {back_steps}, drape loads out of need in flight per step {:.1}, quota {quota}",
        std::env::var("TUILE_EXP_OPTION").unwrap_or_else(|_| "A".into()),
        out_flight_steps as f64 / back_steps.max(1) as f64
    );
    println!(
        "WHY   {name}: under on the way back: mesh {mesh_u}, drape worn under decided {img_u}, layer decided under needed {short_u}; worst wait behind full slots held partly out of need {} ms",
        worst_wait.0 / 1000
    );
    for (k, v) in causes {
        println!("WHY   {name}: {k}: {v}");
    }
}

#[test]
#[ignore = "experiment, local only: prints its measures, asserts nothing"]
fn why_on_a_way_back() {
    why("desktop", Profile::desktop());
    why("headset-90", Profile::headset_90_astc());
    why("web", Profile::web());
    why("handheld", Profile::handheld());
}
