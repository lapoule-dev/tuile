// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the quality deficit is made of, with and without the views ahead
//! ([`tuile_budget_sim::audit`]). Each cell prints one tab-separated `AUD`
//! line (the columns in [`HEADER`]); a window of one scenario prints step
//! by step. Diagnostics, not acceptance: they assert nothing and run long
//! simulations, so they run by name, `--ignored`.

use tuile_budget::Specification;
use tuile_budget_sim::audit::{quantile, Audit};
use tuile_budget_sim::catalogue::named;
use tuile_budget_sim::{run_with, Ahead, Device, Network, Options, Outcome};
use tuile_camera::predict::PredictConfig;

/// The interactive specification, with the overrides of `TUILE_SIM_SPEC`
/// (a query of [`Specification::to_query`]'s keys).
fn spec() -> Specification {
    let q = std::env::var("TUILE_SIM_SPEC").unwrap_or_default();
    Specification::from_query(&format!("spec=interactive&{q}")).expect("a valid query")
}

fn seeds() -> Vec<u64> {
    std::env::var("TUILE_SIM_SEEDS")
        .ok()
        .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
        .filter(|v: &Vec<u64>| !v.is_empty())
        .unwrap_or_else(|| vec![101])
}

fn run(
    name: &str,
    device: Device,
    network: Network,
    seed: u64,
    ahead: &Ahead,
    trace: Option<(u64, u64)>,
) -> Outcome {
    let s = named(name).expect("in the catalogue");
    let options = Options {
        ahead: ahead.clone(),
        audit_trace: trace,
        ..Options::default()
    };
    run_with(&s, device, network, &spec(), seed, &options)
}

fn ahead_of(variant: &str) -> Ahead {
    match variant {
        "off" => Ahead::Nothing,
        "model" => Ahead::Model(PredictConfig::default()),
        _ => Ahead::Known(PredictConfig::default()),
    }
}

const CLASSES: [(Device, Network); 4] = [
    (Device::Desktop, Network::Fast),
    (Device::Phone, Network::Slow),
    (Device::Phone, Network::Fast),
    (Device::SmallPhone, Network::Slow),
];

const MOVING: [&str; 7] = [
    "aggressive-sequence",
    "fast-dive",
    "climb-to-orbit",
    "yaw-sweep",
    "tilt-to-horizon",
    "zoom-thrash",
    "fpv-ridge",
];

const HEADER: &str = "AUD\tclass\tnet\tscenario\tseed\tvariant\tdeficit\tmesh\tdrape\tshort\tmesh_counted\tdrape_counted\tm_waiting\tm_loading\tm_decoded\tm_uploading\tm_on_gpu\tm_evicted_before\tm_untracked\td_waiting\td_loading\td_decoded\td_uploading\td_on_gpu\td_evicted_before\td_untracked\tevicted\tregret\tregret_predicted\tregret_with_pred_delivery\tstarts_present\tstarts_predicted\tstarts_other\tpred_used\tpred_wasted\tpred_wasted_mb\tcold\tcold_predicted\tcold_in_hand\twait_n\twait_p50\twait_p90\twait_sum\twait_before_start_sum\tp_present_p10\tp_present_p50\tp_present_p90\tp_pred_p10\tp_pred_p50\tp_pred_p90\tpred_gpu_p50\tpred_gpu_p90\trelaxed_steps\tholes\tthrash\tbroke";

fn line(c: (Device, Network), s: &str, seed: u64, v: &str, o: &Outcome) -> String {
    let a: &Audit = &o.audit;
    let mut f: Vec<String> = vec![
        "AUD".into(),
        c.0.label().into(),
        c.1.label().into(),
        s.into(),
        seed.to_string(),
        v.into(),
    ];
    let mut x = |v: f64| f.push(format!("{v:.3}"));
    x(o.deficit_level_seconds);
    for k in a.by_kind {
        x(k);
    }
    x(a.mesh_counted);
    x(a.drape_counted);
    for k in a.mesh_by_state {
        x(k);
    }
    for k in a.drape_by_state {
        x(k);
    }
    x(a.evicted.iter().sum::<u64>() as f64);
    x(a.regret.iter().sum::<u64>() as f64);
    x(a.regret_predicted as f64);
    x(a.regret_with_predicted_delivery as f64);
    for k in a.starts {
        x(k as f64);
    }
    x(a.predicted_used as f64);
    x(a.predicted_wasted as f64);
    x(a.predicted_wasted_bytes as f64 / 1e6);
    x(a.cold as f64);
    x(a.cold_predicted as f64);
    x(a.cold_in_hand as f64);
    x(a.waits.len() as f64);
    x(quantile(&a.waits, 0.5));
    x(quantile(&a.waits, 0.9));
    x(a.waits.iter().sum());
    x(a.waits_before_start.iter().sum());
    for q in [0.1, 0.5, 0.9] {
        x(quantile(&a.p_present, q));
    }
    for q in [0.1, 0.5, 0.9] {
        x(quantile(&a.p_predicted, q));
    }
    x(quantile(&a.predicted_gpu_permille, 0.5));
    x(quantile(&a.predicted_gpu_permille, 0.9));
    x(a.relaxed_steps as f64);
    x(o.hole_tile_steps as f64);
    x(o.thrash as f64);
    f.push(o.broke.clone().unwrap_or_default().replace('\t', " "));
    f.join("\t")
}

/// Every class, moving scenario and seed, without and with the views
/// ahead (the motion model's, and the path known): one `AUD` line each.
#[test]
#[ignore = "a diagnostic that prints and asserts nothing, over long simulations: run by name"]
fn what_the_deficit_is_made_of() {
    let mut jobs = Vec::new();
    for c in CLASSES {
        for s in MOVING {
            for k in seeds() {
                for v in ["off", "model", "known"] {
                    jobs.push((c, s, k, v));
                }
            }
        }
    }
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(&(c, s, k, v)) = jobs.get(i) else {
                    break;
                };
                let o = run(s, c.0, c.1, k, &ahead_of(v), None);
                done.lock()
                    .expect("unpoisoned")
                    .push((i, line(c, s, k, v, &o)));
            });
        }
    });
    let mut lines = done.into_inner().expect("unpoisoned");
    lines.sort_by_key(|(i, _)| *i);
    eprintln!("{HEADER}");
    for (_, l) in lines {
        eprintln!("{l}");
    }
}

/// The ten steps of one scenario where the motion model's views ahead add
/// the most deficit, step by step, without and with them: every tile the
/// deficit counts, the state of what it waits for, every eviction. The
/// device, network and scenario from `TUILE_SIM_WINDOW`
/// (`phone,slow,zoom-thrash` by default).
#[test]
#[ignore = "a diagnostic that prints and asserts nothing, over long simulations: run by name"]
fn the_deficit_of_one_window_step_by_step() {
    let w = std::env::var("TUILE_SIM_WINDOW").unwrap_or_else(|_| "phone,slow,zoom-thrash".into());
    let p: Vec<&str> = w.split(',').collect();
    let device = Device::ALL
        .into_iter()
        .find(|d| d.label() == p[0])
        .expect("a device");
    let network = Network::ALL
        .into_iter()
        .find(|n| n.label() == p[1])
        .expect("a network");
    let s = p[2];
    let seed = seeds()[0];
    let off = run(s, device, network, seed, &ahead_of("off"), None);
    let on = run(s, device, network, seed, &ahead_of("model"), None);
    let (a, b) = (&off.audit.per_step, &on.audit.per_step);
    let n = a.len().min(b.len());
    const WIDTH: usize = 10;
    let at = (0..n.saturating_sub(WIDTH))
        .max_by_key(|i| {
            (*i..i + WIDTH)
                .map(|j| i64::from(b[j]) - i64::from(a[j]))
                .sum::<i64>()
        })
        .unwrap_or(0) as u64;
    let window = Some((at, at + WIDTH as u64));
    for what in ["off", "model"] {
        let o = run(s, device, network, seed, &ahead_of(what), window);
        let k = &o.audit.by_kind;
        eprintln!(
            "=== {what}: {s} on {} {}, seed {seed}, steps {at}..{}: run deficit {:.1} level·s (mesh {:.1} drape {:.1} short {:.1}); audit mesh {:.1} drape {:.1}",
            device.label(),
            network.label(),
            at + WIDTH as u64,
            o.deficit_level_seconds,
            k[0],
            k[1],
            k[2],
            o.audit.mesh_counted,
            o.audit.drape_counted,
        );
        for l in &o.audit.trace {
            eprintln!("{l}");
        }
    }
}
