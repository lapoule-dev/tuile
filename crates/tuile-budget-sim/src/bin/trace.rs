// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A scenario played step by step, and what the budget did in each window
//! of it: the ground under its need, who waits and why, the network slots
//! between the present need and the preloads, the GPU bytes against their
//! targets, and the work of a step by pass. What one reads before changing
//! a law of the regulation, and after.
//!
//! ```text
//! cargo run --release -p tuile-budget-sim --bin tuile-budget-trace -- \
//!     <scenario> [--profile desktop|handheld|handheld-low|web] [--seed 98] \
//!     [--window 0.25] [--rest 4] [--stalls] [--net fast] [--detail t]
//! ```
//!
//! `<scenario>` is a name of the catalogue (`aggressive-sequence`,
//! `still-low`, `climb-to-orbit`…), `approach` (the five-second approach
//! the simulation settles its views by, then at rest) or `cold-climb`: three seconds cold at
//! 200 m, a five-second climb to 50 km, then at rest — the session the
//! simulation's `a_cold_climb_never_shows_a_hole` plays. The profiles are
//! the simulation's own, their network stalls off unless `--stalls`.
//!
//! One line a window. Counts are the window's worst step unless said
//! otherwise; `need/pre` reads the present need, then the preloads.

use tuile_budget::stats::{KeptMap, LoadKind, Pass, ScaleCause};
use tuile_budget::{
    Budget, BudgetStats, Class, Decisions, ResourceId, ResourceState, Source, Urgency,
    BLOCKED_LABELS,
};
use tuile_budget_sim::catalogue::{named, scenarios};
use tuile_budget_sim::{Camera, Profile, Sim, SIDE};

fn value(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn number(name: &str, or: f64) -> f64 {
    value(name).and_then(|v| v.parse().ok()).unwrap_or(or)
}

/// The cold climb of `a_cold_climb_never_shows_a_hole`.
fn cold_climb(t: f64) -> Camera {
    let k = ((t - 3.0).max(0.0) / 5.0) * 250f64.log2();
    Camera {
        x: 0.6 * SIDE,
        y: 0.5 * SIDE,
        h: (200.0 * k.exp2()).min(50_000.0),
        heading: 0.0,
        pitch: 30f64.to_radians(),
    }
}

/// The five-second approach to the simulation's home (`scenarios::approach`,
/// twenty kilometres at 2 km), where its settled views then stand: the
/// session `decide_work_grows_with_changes_not_with_the_view` measures.
fn approach(t: f64) -> Camera {
    let k = (t / 5.0).min(1.0);
    Camera {
        x: 0.6 * SIDE - 20_000.0 * (1.0 - k),
        y: 0.5 * SIDE,
        h: 2_000.0,
        heading: 0.0,
        pitch: 30f64.to_radians(),
    }
}

/// The zoom-out of `a_zoom_out_at_the_hard_ceiling_never_deadlocks`.
fn hard_ceiling(t: f64) -> Camera {
    let near = (t.min(5.0) / 5.0).min(1.0);
    let k = ((t - 8.0) / 3.0).clamp(0.0, 1.0);
    Camera {
        x: 0.6 * SIDE - 20_000.0 * (1.0 - near),
        y: 0.5 * SIDE,
        h: 2_000.0 * (25f64.log2() * k).exp2(),
        heading: 0.0,
        pitch: 30f64.to_radians(),
    }
}

/// The climb of `a_fast_zoom_out_returns_under_target_within_the_bound`:
/// the approach and eight seconds at 2 km, a hundredfold in two seconds,
/// then still at 200 km.
fn fast_zoom_out(t: f64) -> Camera {
    let near = (t / 5.0).min(1.0);
    let k = (t - 13.0).clamp(0.0, 2.0);
    Camera {
        x: 0.6 * SIDE - 20_000.0 * (1.0 - near),
        y: 0.5 * SIDE,
        h: (2_000.0 * (10f64.log2() * k).exp2()).min(200_000.0),
        heading: 0.0,
        pitch: 30f64.to_radians(),
    }
}

/// A slow zoom in, as the headless viewer's `p2-slow` flies it: from 70 km
/// down to 5 km in nine seconds, then still.
fn zoom_in_slow(t: f64) -> Camera {
    let k = (t / 9.0).clamp(0.0, 1.0);
    Camera {
        x: 0.6 * SIDE,
        y: 0.5 * SIDE,
        h: 70_000.0 * ((5_000.0f64 / 70_000.0).log2() * k).exp2(),
        heading: 0.0,
        pitch: 30f64.to_radians(),
    }
}

/// The deepest level drawn.
fn deepest(d: &Decisions) -> u32 {
    d.draw
        .items
        .iter()
        .map(|i| i.mesh.tile().terrain_coord().0)
        .max()
        .unwrap_or(0)
}

/// A window's steps, folded.
#[derive(Default)]
struct Window {
    steps: u32,
    deepest: u32,
    exact: u32,
    held: u32,
    fallback: u32,
    lost: u32,
    under_mesh: u32,
    under_imagery: u32,
    underdraped: u32,
    blocked: [u32; BLOCKED_LABELS.len()],
    oldest_ms: u32,
    flying: [[u32; 2]; 2],
    queued: [[u32; 2]; 2],
    slots: [u32; 2],
    starts: [u32; 2],
    cancels: [u32; 3],
    delivered: u32,
    evicted: u32,
    released: u32,
    thrash: u32,
    gpu_permille: [u64; 2],
    work: u32,
    work_by_pass: [u32; Pass::COUNT],
    upkeep_by_map: [u32; KeptMap::COUNT],
    converged: u32,
    /// The network loads started, by the urgency they are wanted at
    /// ([`URGENCIES`]' order, then no longer wanted).
    started_as: [u32; 8],
    /// The network loads in flight at the window's last step, likewise.
    flying_as: [u32; 8],
    /// The level-of-detail scale, its highest in the window (‰).
    scale: u32,
    /// The steps each [`ScaleCause`] raised or held the scale.
    causes: [u32; 6],
    /// Per ground class, the envelope's reserve against its target, its
    /// highest (‰): the line under which the scale may come down.
    env_permille: [u64; 2],
}

/// The urgencies, in their order, by their initial.
const URGENCIES: [(Urgency, char); 7] = [
    (Urgency::Floor, 'F'),
    (Urgency::Hole, 'H'),
    (Urgency::Blocker, 'B'),
    (Urgency::Drape, 'D'),
    (Urgency::Candidate, 'C'),
    (Urgency::Ancestor, 'A'),
    (Urgency::Refresh, 'R'),
];

/// The place of `r`'s urgency this step in [`URGENCIES`]; the last place
/// for a resource nothing wants any more.
fn urgency_of(budget: &Budget, r: ResourceId) -> usize {
    budget
        .resource(r)
        .and_then(|v| v.urgency)
        .and_then(|u| URGENCIES.iter().position(|(x, _)| *x == u))
        .unwrap_or(URGENCIES.len())
}

/// `counts` by urgency, the empty ones left out: `B 3 C 12`.
fn by_urgency(counts: &[u32; 8]) -> String {
    let mut out: Vec<String> = URGENCIES
        .iter()
        .zip(counts)
        .filter(|(_, n)| **n > 0)
        .map(|((_, initial), n)| format!("{initial} {n}"))
        .collect();
    if counts[URGENCIES.len()] > 0 {
        out.push(format!("unwanted {}", counts[URGENCIES.len()]));
    }
    out.join(" ")
}

/// What the budget tracks, by where each resource's copies are, a resource
/// counted once at its most advanced place — on the GPU, on its way there,
/// decoded only (parked: delivered when the view wants it or its class's
/// room grows; held back until a time; ready: a delivery waiting its turn),
/// loading, backing off, or tracked with no copy at all — and the decoded
/// bytes the parked and the ready hold.
fn tracked_by_state(budget: &Budget, now: tuile_budget::Micros) -> String {
    let snap = budget.snapshot();
    let (mut gpu, mut transit, mut loading, mut backoff, mut bare) = (0u32, 0u32, 0u32, 0u32, 0u32);
    let (mut parked, mut later, mut ready) = ((0u32, 0u64), (0u32, 0u64), (0u32, 0u64));
    let mut wanted = [0u32; 3];
    for v in &snap.resources {
        if v.transit.is_some() {
            transit += 1;
        } else if v.gpu.is_some() {
            gpu += 1;
        } else if let Some((_, cost, _, _)) = v.cpu {
            let (slot, k) = if v.deliver_after.0 == u64::MAX {
                (&mut parked, 0)
            } else if v.deliver_after > now {
                (&mut later, 1)
            } else {
                (&mut ready, 2)
            };
            slot.0 += 1;
            slot.1 += cost.transfer.0;
            if budget.want_reason(v.id).is_some() {
                wanted[k] += 1;
            }
        } else if v.load.is_some() {
            loading += 1;
        } else if v.failures > 0 {
            backoff += 1;
        } else {
            bare += 1;
        }
    }
    format!(
        "tracked {}: gpu {gpu}, transit {transit}, decoded only: parked {} ({} KiB, {} wanted) \
         held back {} ({} KiB, {} wanted) ready {} ({} KiB, {} wanted), loading {loading}, \
         backing off {backoff}, no copy {bare}",
        snap.resources.len(),
        parked.0,
        parked.1 >> 10,
        wanted[0],
        later.0,
        later.1 >> 10,
        wanted[1],
        ready.0,
        ready.1 >> 10,
        wanted[2],
    )
}

/// The two classes a globe loads: its meshes and its drapes.
const GROUND: [Class; 2] = [Class::TerrainMesh, Class::Drape];

impl Window {
    fn add(&mut self, d: &Decisions, budget: &Budget, flying: &mut Vec<ResourceId>) {
        let s: &BudgetStats = &d.stats;
        self.steps += 1;
        for start in d.start.iter().filter(|x| x.source == Source::Network) {
            self.started_as[urgency_of(budget, start.resource)] += 1;
            flying.push(start.resource);
        }
        flying.retain(|r| {
            budget.resource(*r).is_some_and(|v| {
                matches!(
                    v.state,
                    ResourceState::Loading {
                        source: Source::Network
                    }
                )
            })
        });
        self.flying_as = [0; 8];
        for r in flying.iter() {
            self.flying_as[urgency_of(budget, *r)] += 1;
        }
        self.deepest = self.deepest.max(deepest(d));
        self.exact = self.exact.max(s.exact);
        self.held = self.held.max(s.held);
        self.fallback = self.fallback.max(s.fallback);
        self.lost = self.lost.max(s.lost);
        self.under_mesh = self.under_mesh.max(s.deficit.mesh_under_tiles);
        self.under_imagery = self.under_imagery.max(s.deficit.imagery_under_tiles);
        self.underdraped = self.underdraped.max(s.underdraped);
        for (i, class) in GROUND.iter().enumerate() {
            let mut blocked = [0u32; BLOCKED_LABELS.len()];
            for level in &s.levels.blocked[*class] {
                for (sum, n) in blocked.iter_mut().zip(level) {
                    *sum += n;
                }
            }
            for (worst, n) in self.blocked.iter_mut().zip(blocked) {
                *worst = (*worst).max(n);
            }
            for level in &s.levels.blocked_oldest_ms[*class] {
                for ms in level {
                    self.oldest_ms = self.oldest_ms.max(*ms);
                }
            }
            for (into, from) in [
                (&mut self.flying[i], &s.levels.in_flight[*class]),
                (&mut self.queued[i], &s.levels.queued[*class]),
            ] {
                let sum = from
                    .iter()
                    .fold([0u32; 2], |a, l| [a[0] + l[0], a[1] + l[1]]);
                into[0] = into[0].max(sum[0]);
                into[1] = into[1].max(sum[1]);
            }
            self.slots[i] = self.slots[i].max(s.envelope_slots[*class]);
            let target = s.target[*class].0.max(1);
            self.gpu_permille[i] = self.gpu_permille[i].max(s.gpu[*class].0 * 1_000 / target);
            self.env_permille[i] =
                self.env_permille[i].max(s.envelope[*class].0.saturating_mul(1_000) / target);
        }
        self.scale = self.scale.max(s.sse_scale_milli);
        for (n, cause) in self.causes.iter_mut().zip(ScaleCause::ALL) {
            *n += u32::from(s.scale_cause & cause.bit() != 0);
        }
        self.starts[0] += s.started_local;
        self.starts[1] += s.started_network;
        for (sum, n) in self.cancels.iter_mut().zip(s.cancels) {
            *sum += n;
        }
        self.delivered += s.delivered;
        self.evicted += s.evicted;
        self.released += s.released;
        self.thrash += s.thrash;
        if s.work >= self.work {
            self.work = s.work;
            self.work_by_pass = s.work_by_pass;
            self.upkeep_by_map = s.upkeep_by_map;
        }
        self.converged += u32::from(s.converged);
    }

    fn line(&self, t: f64, h: f64) -> String {
        let blocked: Vec<String> = BLOCKED_LABELS
            .iter()
            .zip(self.blocked)
            .filter(|(_, n)| *n > 0)
            .map(|(label, n)| format!("{label} {n}"))
            .collect();
        let mut passes: Vec<(u32, &str)> = self
            .work_by_pass
            .iter()
            .copied()
            .zip(Pass::labels())
            .collect();
        passes.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut top: Vec<String> = passes
            .iter()
            .take(6)
            .filter(|(n, _)| *n > 0)
            .map(|(n, pass)| format!("{pass} {n}"))
            .collect();
        // The upkeep by the kept map that spent it, its three largest.
        let mut maps: Vec<(u32, &str)> = self
            .upkeep_by_map
            .iter()
            .copied()
            .zip(KeptMap::labels())
            .collect();
        maps.sort_by_key(|a| std::cmp::Reverse(a.0));
        let kept: Vec<String> = maps
            .iter()
            .take(3)
            .filter(|(n, _)| *n > 0)
            .map(|(n, map)| format!("{map} {n}"))
            .collect();
        if !kept.is_empty() {
            top.push(format!("upkeep of {}", kept.join(" / ")));
        }
        format!(
            "{t:6.2} s  h {h:8.0}  deepest {:2}  drawn {:3}/{:3}/{:3}  lost {}  under {:3}/{:3}  underdraped {:3}  \
             mesh fly {:2}/{:2} queue {:4}/{:5} slots {:2}  drape fly {:2}/{:2} queue {:4}/{:5} slots {:2}  \
             starts {:3}+{:3}  cancels {}/{}/{}  delivered {:3}  evicted {:3}  released {:3}  thrash {:2}  \
             gpu {:4}/{:4} ‰  work {:6} ({})  converged {}/{}  oldest {:5} ms  [{}]  started as [{}]  flying as [{}]  \
             scale {:4} ‰ for [{}]  envelope {:4}/{:4} ‰",
            self.deepest,
            self.exact,
            self.held,
            self.fallback,
            self.lost,
            self.under_mesh,
            self.under_imagery,
            self.underdraped,
            self.flying[0][0],
            self.flying[0][1],
            self.queued[0][0],
            self.queued[0][1],
            self.slots[0],
            self.flying[1][0],
            self.flying[1][1],
            self.queued[1][0],
            self.queued[1][1],
            self.slots[1],
            self.starts[0],
            self.starts[1],
            self.cancels[0],
            self.cancels[1],
            self.cancels[2],
            self.delivered,
            self.evicted,
            self.released,
            self.thrash,
            self.gpu_permille[0],
            self.gpu_permille[1],
            self.work,
            top.join(", "),
            self.converged,
            self.steps,
            self.oldest_ms,
            blocked.join(", "),
            by_urgency(&self.started_as),
            by_urgency(&self.flying_as),
            self.scale,
            ScaleCause::ALL
                .iter()
                .zip(self.causes)
                .filter(|(_, n)| *n > 0)
                .map(|(c, n)| format!("{c:?} {n}"))
                .collect::<Vec<_>>()
                .join(", "),
            self.env_permille[0],
            self.env_permille[1],
        )
    }
}

/// What a step's need asks for, by list: how many tiles and between which
/// levels — the drawn, the blockers, the ancestors, and the candidates by
/// the kind of pose that wants them (the first of their uses).
fn asked(need: &tuile_budget::NeedSet) -> String {
    fn span<'a>(tiles: impl Iterator<Item = &'a tuile_budget::TileId>) -> String {
        let levels: Vec<u32> = tiles.map(|t| t.terrain_coord().0).collect();
        match (levels.iter().min(), levels.iter().max()) {
            (Some(lo), Some(hi)) => format!("{} L{lo}-{hi}", levels.len()),
            _ => "0".to_owned(),
        }
    }
    let kind = |k: Option<tuile_budget::UseKind>| {
        span(
            need.candidates
                .iter()
                .filter(|(_, n)| n.uses.first().map(|u| u.kind) == k)
                .map(|(t, _)| t),
        )
    };
    format!(
        "asked: drawn {}  blockers {}  ancestors {}  candidates exact {} predicted {} reachable {} other {}",
        span(need.drawn.iter().map(|(t, _)| t)),
        span(need.blockers.iter().map(|(t, _)| t)),
        span(need.ancestors.iter().map(|(t, _)| t)),
        kind(Some(tuile_budget::UseKind::Exact)),
        kind(Some(tuile_budget::UseKind::Predicted)),
        kind(Some(tuile_budget::UseKind::Reachable)),
        kind(None),
    )
}

fn main() {
    let Some(name) = std::env::args().nth(1).filter(|a| !a.starts_with("--")) else {
        let names: Vec<&str> = scenarios().iter().map(|s| s.name).collect();
        eprintln!(
            "usage: tuile-budget-trace <scenario> [--profile p] [--seed n] [--window s] [--rest s] [--stalls] [--net fast] [--detail t] [--states]\n\
             scenarios: approach, tour [--seconds s], cold-climb, hard-ceiling, fast-zoom-out, zoom-in-slow, {}",
            names.join(", ")
        );
        std::process::exit(2);
    };
    let (path, seconds): (Box<dyn Fn(f64) -> Camera>, f64) = if name == "approach" {
        (Box::new(approach), 5.0)
    } else if name == "tour" {
        // The endurance test's tour (`soak::tour`): four minutes a loop.
        (Box::new(tuile_budget_sim::tour), number("--seconds", 300.0))
    } else if name == "cold-climb" {
        (Box::new(cold_climb), 10.0)
    } else if name == "hard-ceiling" {
        (Box::new(hard_ceiling), 11.0)
    } else if name == "zoom-in-slow" {
        (Box::new(zoom_in_slow), 9.0)
    } else if name == "fast-zoom-out" {
        (Box::new(fast_zoom_out), 15.0)
    } else {
        let Some(s) = named(&name) else {
            eprintln!("no scenario named {name}");
            std::process::exit(2);
        };
        (Box::new(s.path), s.seconds)
    };
    let mut profile = match value("--profile").as_deref() {
        Some("handheld") => Profile::handheld(),
        Some("handheld-low") => Profile::handheld_low(),
        Some("web") => Profile::web(),
        _ => Profile::desktop(),
    };
    if name == "hard-ceiling" {
        // The test's small phone: its terrain at the ceiling.
        profile = Profile::handheld_low();
        profile.budget.hard_limit[tuile_budget::Class::TerrainMesh] = tuile_budget::Bytes::mib(40);
        profile.budget.target[tuile_budget::Class::TerrainMesh] = tuile_budget::Bytes::mib(28);
        profile.budget.pinned_level = Some(2);
    }
    if !std::env::args().any(|a| a == "--stalls") && name != "hard-ceiling" {
        for s in [&mut profile.net.meshes, &mut profile.net.imagery] {
            s.stall_permille = 0;
        }
    }
    if value("--net").as_deref() == Some("fast") {
        // The device on a good connection: 20 ms, 50 MB/s, nothing failing.
        for s in [&mut profile.net.meshes, &mut profile.net.imagery] {
            s.base_ms = 20.0;
            s.jitter_ms = 10.0;
            s.bandwidth = 50.0e6;
            s.fail_permille = 0;
        }
        profile.net.local_ms = 3.0;
    }
    let window = number("--window", 0.25);
    let rest = number("--rest", 4.0);
    println!(
        "{name} on {}, seed {}: drawn exact/held/fallback; under need mesh/imagery; \
         fly and queue need/preload; starts local+network; cancels exchanged/timeout/preempted",
        profile.name,
        number("--seed", 98.0) as u64
    );
    let mut sim = Sim::new(profile, number("--seed", 98.0) as u64);
    // A specification other than the profile's: `--spec in_flight_drape=128`
    // (a query, as a steering link or the tuner gives it).
    if let Some(query) = value("--spec") {
        let base = tuile_budget::Specification::interactive().to_query();
        let spec = tuile_budget::Specification::from_query(&format!("{base}&{query}"))
            .unwrap_or_else(|e| {
                eprintln!("--spec {query}: {e:?}");
                std::process::exit(2);
            });
        if let Err(e) = sim.budget.specify(spec) {
            eprintln!("--spec {query}: {e:?}");
            std::process::exit(2);
        }
    }
    let mut current = Window::default();
    let mut flying: Vec<ResourceId> = Vec::new();
    let mut edge = window;
    let detail = number("--detail", f64::INFINITY);
    let states = std::env::args().any(|a| a == "--states");
    let mut detailed = 0u32;
    // The window's score events by side, reason, class and level, and how
    // often each resource was delivered in it.
    let mut why: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    let mut delivered: std::collections::BTreeMap<ResourceId, u32> =
        std::collections::BTreeMap::new();
    let mut h = 0.0;
    loop {
        let t = sim.now.0 as f64 / 1e6;
        if t >= seconds + rest {
            break;
        }
        let cam = path(t.min(seconds));
        h = cam.h;
        let (need, d) = sim.step(cam);
        current.add(&d, &sim.budget, &mut flying);
        for e in &d.scores {
            let key = format!(
                "{} {} {:?} L{}",
                e.side.label(),
                e.reason.label(),
                e.class,
                e.level
            );
            *why.entry(key).or_insert(0u32) += 1;
        }
        for (r, _) in &d.deliver {
            *delivered.entry(*r).or_insert(0u32) += 1;
        }
        // `--detail t`: from `t` seconds, twelve steps written whole — each
        // delivery and each eviction, with what wants the resource.
        let at = sim.now.0 as f64 / 1e6;
        if at >= detail && detailed < 24 {
            detailed += 1;
            let seen = |r: ResourceId| {
                sim.budget
                    .resource(r)
                    .map(|v| format!("{:?} {:?} protected {:?}", v.state, v.urgency, v.protected))
                    .unwrap_or_else(|| "untracked".to_owned())
            };
            println!(
                "  step at {at:.3} s: sse scale {} ‰, drawn {} blockers {} candidates {}, decoded {:?}, gpu {:?} target {:?}",
                d.stats.sse_scale_milli,
                need.drawn.len(),
                need.blockers.len(),
                need.candidates.len(),
                d.stats.decoded,
                d.stats.gpu,
                d.stats.target
            );
            // What is on its way to the GPU, by what wants it now, and what
            // the frame's plan sends of it: a delivery waits on the credit
            // these bytes hold.
            let mut transit = [(0u32, 0u64); 3];
            for v in &sim.budget.snapshot().resources {
                if let Some((_, cost, _)) = v.transit {
                    // By the want of the step (`Budget::want_urgency`), not by the
                    // rank kept: nothing in transit is a job, so none has a
                    // rank.
                    let k = match sim.budget.want_urgency(v.id) {
                        Some(u) if LoadKind::of(Some(u)) == LoadKind::Need => 0,
                        Some(_) => 1,
                        None => 2,
                    };
                    transit[k].0 += 1;
                    transit[k].1 += cost.transfer.0;
                    if k == 2 && transit[2].0 <= 3 {
                        println!(
                            "    in transit, unwanted: {:?} L{} cost {:?} last needed {:?} unneeded since {:?} deliver_after {:?} discards {}",
                            v.id, v.level, cost, v.last_needed, v.unneeded_since, v.deliver_after, v.discards
                        );
                    }
                }
            }
            // In transit by tile — what the plan sends whole: the largest.
            let mut by_tile: std::collections::BTreeMap<tuile_budget::TileId, (u32, u64, u32)> =
                std::collections::BTreeMap::new();
            for v in &sim.budget.snapshot().resources {
                if let Some((_, cost, _)) = v.transit {
                    let e = by_tile.entry(v.id.tile()).or_insert((0, 0, v.level));
                    e.0 += 1;
                    e.1 += cost.transfer.0;
                }
            }
            let mut largest: Vec<_> = by_tile.into_iter().collect();
            largest.sort_by_key(|(_, e)| std::cmp::Reverse(e.1));
            let largest: Vec<String> = largest
                .iter()
                .take(4)
                .map(|(t, e)| {
                    let want = sim
                        .budget
                        .want_reason(ResourceId::Mesh(*t))
                        .map(|w| format!("{w:?}"))
                        .unwrap_or_else(|| "-".to_owned());
                    format!("L{} {} items {} KiB ({want})", e.2, e.0, e.1 >> 10)
                })
                .collect();
            println!("    in transit by tile, largest: {}", largest.join("; "));
            println!(
                "    in transit {:?}: need {} ({} KiB) preload {} ({} KiB) unwanted {} ({} KiB); plan {} items {} KiB; in flight {:?}",
                d.stats.in_transit,
                transit[0].0,
                transit[0].1 >> 10,
                transit[1].0,
                transit[1].1 >> 10,
                transit[2].0,
                transit[2].1 >> 10,
                d.upload_plan.items.len(),
                d.upload_plan.bytes.0 >> 10,
                d.stats.in_flight,
            );
            for (r, _) in &d.deliver {
                println!("    deliver {r:?}: {}", seen(*r));
            }
            for r in &d.evict {
                let why = d.scores.iter().find(|e| e.resource == *r).map(|e| {
                    format!(
                        "{} p {} score {}",
                        e.reason.label(),
                        e.terms.p,
                        e.terms.score
                    )
                });
                println!(
                    "    evict   {r:?}: {} ({})",
                    seen(*r),
                    why.unwrap_or_default()
                );
            }
        }
        let t = sim.now.0 as f64 / 1e6;
        if t >= edge {
            let reasons: Vec<String> = why.iter().map(|(k, n)| format!("{k} ×{n}")).collect();
            let again = delivered.values().filter(|n| **n > 1).count();
            println!(
                "{}  {}  why [{}]  delivered {} resources, {} of them more than once",
                current.line(t, h),
                asked(&need),
                reasons.join(", "),
                delivered.len(),
                again
            );
            if states {
                println!("    {}", tracked_by_state(&sim.budget, sim.now));
            }
            why.clear();
            delivered.clear();
            current = Window::default();
            edge += window;
        }
    }
    if current.steps > 0 {
        println!("{}", current.line(sim.now.0 as f64 / 1e6, h));
    }
}
