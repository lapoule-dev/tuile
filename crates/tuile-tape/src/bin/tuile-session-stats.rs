// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What a session log says of the four things a run is judged on, in one
//! table a log: ground drawn under its need, tiles waiting and why, the GPU
//! budget against its targets, and what the run costs the CPU and the GPU.
//!
//! A session log is what a headless run writes
//! (`tuile_viewer::control::log`): a `/state` a step (the frame, how long it
//! took, the engine's numbers) and a `/budget/step` a step (the budget's
//! published signals). This reads both and counts; it decides nothing.
//!
//! ```text
//! cargo run --release -p tuile-tape --bin tuile-session-stats -- run.mcap [more.mcap…]
//! cargo run --release -p tuile-tape --bin tuile-session-stats -- --dump run.mcap
//! cargo run --release -p tuile-tape --bin tuile-session-stats -- --lines /state run.mcap
//! ```
//!
//! `--dump` prints the first and the last message of each topic as they are
//! written, to read a field this table does not show. `--lines <topic>`
//! prints every message of one topic, a line each: a run read step by step.

use serde_json::Value;
use tuile_tape::message::Decoder;

/// The budget's classes, in the order its per-class signals are written.
const CLASSES: [&str; 5] = ["terrain mesh", "3D Tiles mesh", "drape", "overlay", "sea"];

/// The upper bounds of the wait histograms' buckets, milliseconds
/// (`tuile_budget::timings::LE`).
const WAIT_LE: [f64; 18] = [
    0.0,
    1.0,
    3.0,
    7.0,
    15.0,
    31.0,
    63.0,
    127.0,
    255.0,
    511.0,
    1023.0,
    2047.0,
    4095.0,
    8191.0,
    16383.0,
    32767.0,
    65535.0,
    f64::INFINITY,
];

/// A number out of a JSON value: itself, or the sum of every number under
/// it (a per-class or per-reason signal), or 0.
fn sum(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::Array(a) => a.iter().map(sum).sum(),
        Value::Object(o) => o.values().map(sum).sum(),
        _ => 0.0,
    }
}

/// The numbers of a per-class signal, one a class (a class's own breakdown
/// summed).
fn each(v: &Value) -> Vec<f64> {
    match v {
        Value::Array(a) => a.iter().map(sum).collect(),
        other => vec![sum(other)],
    }
}

/// One column of a per-class signal written as rows (`[[a, b], …]`).
fn column(v: &Value, i: usize) -> Vec<f64> {
    match v {
        Value::Array(a) => a.iter().map(|row| sum(&row[i])).collect(),
        _ => Vec::new(),
    }
}

fn at<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
    let mut v = v;
    for key in path {
        v = &v[*key];
    }
    v
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn mib(bytes: f64) -> f64 {
    bytes / (1024.0 * 1024.0)
}

fn worst(values: &[f64]) -> f64 {
    values.iter().copied().fold(0.0, f64::max)
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn steps_over(values: &[f64], bound: f64) -> usize {
    values.iter().filter(|v| **v > bound).count()
}

/// The steps of one topic, parsed.
fn topic(bytes: &[u8], name: &str) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    let mut decoder = Decoder::default();
    for message in mcap::MessageStream::new(bytes)? {
        let message = message?;
        if message.channel.topic == name {
            out.push(decoder.document(&message.channel, &message.data)?);
        }
    }
    Ok(out)
}

fn dump(path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read(path)?;
    let mut seen: std::collections::BTreeMap<String, (usize, String, String)> =
        std::collections::BTreeMap::new();
    let mut decoder = Decoder::default();
    for message in mcap::MessageStream::new(&bytes)? {
        let message = message?;
        // A channel that does not decode (a raw plane, say) is shown as
        // that: its topic, its encoding and why.
        let text = match decoder.text(&message.channel, &message.data) {
            Ok(text) => text.into_owned(),
            Err(e) => e.to_string(),
        };
        let short: String = text.chars().take(8_000).collect();
        let entry = seen
            .entry(message.channel.topic.clone())
            .or_insert_with(|| (0, short.clone(), String::new()));
        entry.0 += 1;
        entry.2 = short;
    }
    for (name, (count, first, last)) in seen {
        println!("== {name}: {count} message(s)\n-- first\n{first}\n-- last\n{last}");
    }
    Ok(())
}

/// Every message of `topic`, one line each as it was written: a run read
/// step by step, by whatever reads lines of JSON.
fn lines(path: &str, topic: &str) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read(path)?;
    let mut decoder = Decoder::default();
    for message in mcap::MessageStream::new(&bytes)? {
        let message = message?;
        if message.channel.topic == topic {
            println!("{}", decoder.text(&message.channel, &message.data)?);
        }
    }
    Ok(())
}

/// A counter's growth over the steps, read by `pick`: its increases summed,
/// and a fall taken as the counter starting again from zero (a log opens on
/// the totals of the session before it).
fn growth(steps: &[Value], pick: impl Fn(&Value) -> f64) -> f64 {
    let mut total = 0.0;
    let mut last: Option<f64> = None;
    for step in steps {
        let now = pick(step);
        match last {
            Some(before) if now >= before => total += now - before,
            Some(_) => total += now,
            None => {}
        }
        last = Some(now);
    }
    total
}

/// The growth over the steps of the counter at `path`.
fn grown(steps: &[Value], path: &[&str]) -> f64 {
    growth(steps, |b| sum(at(b, path)))
}

/// The growth over the steps of one class's share of a per-class counter.
fn grown_of(steps: &[Value], key: &str, class: usize) -> f64 {
    growth(steps, |b| each(&b[key]).get(class).copied().unwrap_or(0.0))
}

/// The growth over the steps of one column of a per-class counter, every
/// class together.
fn grown_column(steps: &[Value], key: &str, i: usize) -> f64 {
    growth(steps, |b| column(&b[key], i).iter().sum::<f64>())
}

/// A wait histogram's count, and the bucket bound under which `q` of its
/// waits ended, milliseconds.
fn waits(histogram: &Value, q: f64) -> (f64, f64) {
    let counts = each(histogram);
    let total: f64 = counts.iter().sum();
    if total == 0.0 {
        return (0.0, 0.0);
    }
    let mut seen = 0.0;
    for (i, n) in counts.iter().enumerate() {
        seen += n;
        if seen >= total * q {
            return (total, WAIT_LE.get(i).copied().unwrap_or(f64::INFINITY));
        }
    }
    (total, f64::INFINITY)
}

/// The reasons of a `{reason: n}` signal with something in them, the most
/// lasting first: over the steps, the worst value and the steps it was not
/// zero.
fn reasons(steps: &[Value], key: &str) -> Vec<(String, f64, usize)> {
    let mut by: std::collections::BTreeMap<String, (f64, usize)> =
        std::collections::BTreeMap::new();
    for step in steps {
        if let Value::Object(o) = &step[key] {
            for (reason, n) in o {
                let n = sum(n);
                let entry = by.entry(reason.clone()).or_insert((0.0, 0));
                entry.0 = entry.0.max(n);
                entry.1 += usize::from(n > 0.0);
            }
        }
    }
    let mut out: Vec<_> = by
        .into_iter()
        .filter(|(_, (worst, _))| *worst > 0.0)
        .map(|(reason, (worst, steps))| (reason, worst, steps))
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.2));
    out
}

fn report(path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read(path)?;
    let states = topic(&bytes, "/state")?;
    let budget: Vec<Value> = topic(&bytes, "/budget/step")?
        .into_iter()
        .filter(|v| !v.is_null())
        .collect();
    println!("== {path}");
    let seconds = states.last().map_or(0.0, |s| sum(&s["seconds"]));
    let drawn = states.iter().filter(|s| s["drew"] == true).count();
    let n = budget.len();
    println!(
        "   {} steps ({drawn} drawn) over {seconds:.1} s, {n} budget steps",
        states.len(),
    );
    if budget.is_empty() || states.is_empty() {
        println!("   nothing to count");
        return Ok(());
    }
    let series = |path: &[&str]| -> Vec<f64> { budget.iter().map(|b| sum(at(b, path))).collect() };
    let columns = |key: &str, i: usize| -> Vec<f64> {
        budget
            .iter()
            .map(|b| column(&b[key], i).iter().sum())
            .collect()
    };

    // 1. Ground under its need.
    let underdraped = series(&["underdraped_tiles"]);
    let under_mesh = series(&["under_need_tiles", "mesh"]);
    let under_imagery = series(&["under_need_tiles", "imagery"]);
    let deficit_mesh = series(&["deficit_levels", "mesh"]);
    let deficit_imagery = series(&["deficit_levels", "imagery"]);
    let bare = series(&["bare_items"]);
    let lost = series(&["lost_tiles"]);
    let fallback = series(&["drawn_tiles", "fallback"]);
    let held = series(&["drawn_tiles", "held"]);
    let depth = series(&["fallback_depth_max"]);
    let still = series(&["under_need_still_micros"]);
    println!("   1. ground under its need");
    println!(
        "      underdraped tiles: worst {:.0}, mean {:.1}, on {} of {n} steps",
        worst(&underdraped),
        mean(&underdraped),
        steps_over(&underdraped, 0.0),
    );
    println!(
        "      under need, mesh: worst {:.0} tiles ({:.0} levels), on {} steps; imagery: worst {:.0} tiles ({:.0} levels), on {} steps",
        worst(&under_mesh),
        worst(&deficit_mesh),
        steps_over(&under_mesh, 0.0),
        worst(&under_imagery),
        worst(&deficit_imagery),
        steps_over(&under_imagery, 0.0),
    );
    println!(
        "      drawn by a fallback: worst {:.0} (depth {:.0}), on {} steps; held: worst {:.0}, on {} steps",
        worst(&fallback),
        worst(&depth),
        steps_over(&fallback, 0.0),
        worst(&held),
        steps_over(&held, 0.0),
    );
    println!(
        "      bare items: worst {:.0} on {} steps; lost tiles: worst {:.0} on {} steps; still and under need: {:.2} s at worst",
        worst(&bare),
        steps_over(&bare, 0.0),
        worst(&lost),
        steps_over(&lost, 0.0),
        worst(&still) / 1e6,
    );
    if let Some(last) = budget.last() {
        println!(
            "      at the end: {} underdraped, {} under need (mesh), {} under need (imagery); imagery over terrain {}",
            last["underdraped_tiles"],
            at(last, &["under_need_tiles", "mesh"]),
            at(last, &["under_need_tiles", "imagery"]),
            last["imagery_over_terrain"],
        );
    }

    // 2. Waiting.
    println!("   2. waiting");
    for (reason, tiles, steps) in reasons(&budget, "blocked_tiles") {
        let oldest = budget
            .iter()
            .map(|b| sum(at(b, &["blocked_oldest_millis", &reason])))
            .fold(0.0, f64::max);
        println!(
            "      blocked, {reason}: worst {tiles:.0} tiles, on {steps} steps, the oldest {:.2} s",
            oldest / 1e3
        );
    }
    if let Some(last) = budget.last() {
        for kind in ["first", "reload_5s", "reload_30s"] {
            let histogram = at(last, &["waits_millis", kind]);
            let (count, p50) = waits(histogram, 0.5);
            let (_, p95) = waits(histogram, 0.95);
            let (_, p100) = waits(histogram, 1.0);
            if count > 0.0 {
                println!(
                    "      waits ended, {kind}: {count:.0}; half under {p50:.0} ms, 95 % under {p95:.0} ms, all under {p100:.0} ms"
                );
            }
        }
        println!(
            "      reloads by the reason of the eviction undone (headroom, below floor value, make room, recycled): {}",
            last["reload_reasons"]
        );
    }
    let queued_need = columns("queued", 0);
    let queued_preload = columns("queued", 1);
    let flying_need = columns("flying", 0);
    let flying_preload = columns("flying", 1);
    println!(
        "      ranked and not started: need worst {:.0} (mean {:.1}), preload worst {:.0} (mean {:.1})",
        worst(&queued_need),
        mean(&queued_need),
        worst(&queued_preload),
        mean(&queued_preload),
    );
    println!(
        "      in flight: need worst {:.0} (mean {:.1}), preload worst {:.0} (mean {:.1}); steps with a need ranked while preloads fly: {}",
        worst(&flying_need),
        mean(&flying_need),
        worst(&flying_preload),
        mean(&flying_preload),
        queued_need
            .iter()
            .zip(&flying_preload)
            .filter(|(q, f)| **q > 0.0 && **f > 0.0)
            .count(),
    );
    let converged = budget.iter().filter(|b| b["converged"] == true).count();
    let last_unconverged = budget
        .iter()
        .zip(&states)
        .filter(|(b, _)| b["converged"] != true)
        .map(|(_, s)| sum(&s["seconds"]))
        .fold(0.0, f64::max);
    println!(
        "      converged on {converged} of {n} steps; the last step not converged at {last_unconverged:.1} s of {seconds:.1} s"
    );
    println!(
        "      starts {:.0} (local {:.0}, network {:.0}), completions {:.0}; cancels: exchanged {:.0}, timeout {:.0}, preempted {:.0}; failures {:.0}; local waits {:.0}",
        grown(&budget, &["starts_total"]),
        grown_column(&budget, "starts_total", 0),
        grown_column(&budget, "starts_total", 1),
        grown(&budget, &["completions_total"]),
        grown(&budget, &["cancels_total", "exchanged"]),
        grown(&budget, &["cancels_total", "timeout"]),
        grown(&budget, &["cancels_total", "preempted"]),
        grown(&budget, &["failures_total"]),
        grown(&budget, &["local_waits_total"]),
    );

    // 3. The GPU budget against its targets.
    println!("   3. GPU budget (MiB)");
    for (class, name) in CLASSES.iter().enumerate() {
        let pick = |b: &Value, key: &str| each(&b[key]).get(class).copied().unwrap_or(0.0);
        let held: Vec<f64> = budget.iter().map(|b| pick(b, "bytes")).collect();
        if worst(&held) == 0.0 {
            continue;
        }
        let at_worst = held
            .iter()
            .enumerate()
            .fold(
                (0usize, 0.0f64),
                |best, (i, v)| {
                    if *v > best.1 {
                        (i, *v)
                    } else {
                        best
                    }
                },
            )
            .0;
        let b = &budget[at_worst];
        let over = |key: &str, share: f64| {
            budget
                .iter()
                .zip(&held)
                .filter(|(b, h)| **h > pick(b, key) * share)
                .count()
        };
        let transit: Vec<f64> = budget
            .iter()
            .map(|b| column(&b["bytes"], 1).get(class).copied().unwrap_or(0.0))
            .collect();
        let protected: Vec<f64> = budget.iter().map(|b| pick(b, "protected_bytes")).collect();
        let overflow: Vec<f64> = budget.iter().map(|b| pick(b, "overflow_bytes")).collect();
        println!(
            "      {name}: worst {:.1} against a target of {:.1} and a hard limit of {:.1}; over its target on {} steps ({:.1} s), over its hard limit on {}; {:.1} at the end",
            mib(held[at_worst]),
            mib(pick(b, "target_bytes")),
            mib(pick(b, "hard_limit_bytes")),
            over("target_bytes", 1.0),
            grown_of(&budget, "over_target_micros_total", class) / 1e6,
            over("hard_limit_bytes", 1.0),
            mib(held.last().copied().unwrap_or(0.0)),
        );
        println!(
            "         protected: worst {:.1}, {:.1} at the end; in transit: worst {:.1}; overflow: worst {:.1}; over 98 % of its target on {} steps",
            mib(worst(&protected)),
            mib(protected.last().copied().unwrap_or(0.0)),
            mib(worst(&transit)),
            mib(worst(&overflow)),
            over("target_bytes", 0.98),
        );
        println!(
            "         uploads {:.0} ({:.1} MiB); evictions {:.0}; releases {:.0}; starts wasted {:.0}",
            grown_of(&budget, "uploads_total", class),
            mib(grown_of(&budget, "upload_bytes_total", class)),
            grown_of(&budget, "evictions_total", class),
            grown_of(&budget, "releases_total", class),
            grown_of(&budget, "wasted_starts_total", class),
        );
    }
    let decoded = series(&["decoded_bytes"]);
    let scale = series(&["sse_scale_milli"]);
    let pressure = series(&["pressure_level"]);
    println!(
        "      decoded copies: worst {:.1}, {:.1} at the end; relaxed (scale over 1000 ‰) on {} steps, worst {:.0} ‰; under pressure on {} steps",
        mib(worst(&decoded)),
        mib(decoded.last().copied().unwrap_or(0.0)),
        steps_over(&scale, 1000.0),
        worst(&scale),
        steps_over(&pressure, 0.0),
    );
    println!(
        "      thrash {:.0}, rereads {:.0}, swap gaps {:.0}, flaps: terrain {:.0}, imagery {:.0}; upload deferrals {:.0}",
        grown(&budget, &["thrash_total"]),
        grown(&budget, &["rereads_total"]),
        grown(&budget, &["swap_gaps_total"]),
        grown(&budget, &["flaps_total", "terrain"]),
        grown(&budget, &["flaps_total", "imagery"]),
        grown(&budget, &["deadline_deferrals_total"]),
    );

    // 4. What the run costs.
    let mut took: Vec<f64> = states
        .iter()
        .filter(|s| s["drew"] == true)
        .map(|s| sum(&s["took"]) * 1e3)
        .collect();
    took.sort_by(f64::total_cmp);
    let decide_steps = grown(&budget, &["decide_steps"]);
    let decide_sum = grown(&budget, &["decide_micros_sum"]);
    let work = series(&["decide_work"]);
    println!("   4. what the run costs");
    println!(
        "      frame (turn, draw, read-back): p50 {:.1} ms, p95 {:.1} ms, p99 {:.1} ms, worst {:.1} ms",
        quantile(&took, 0.5),
        quantile(&took, 0.95),
        quantile(&took, 0.99),
        took.last().copied().unwrap_or(0.0),
    );
    println!(
        "      decide: {decide_steps:.0} steps, {:.2} s in all ({:.1} % of the run), mean {:.0} µs, peak {:.0} µs",
        decide_sum / 1e6,
        if seconds > 0.0 {
            decide_sum / 1e4 / seconds
        } else {
            0.0
        },
        if decide_steps > 0.0 {
            decide_sum / decide_steps
        } else {
            0.0
        },
        worst(&series(&["decide_peak_micros"])),
    );
    println!(
        "      decide work a step: worst {:.0}, mean {:.0}; {:.0} in all; tracked resources: worst {:.0}; request heap: worst {:.0}",
        worst(&work),
        mean(&work),
        grown(&budget, &["decide_work_total"]),
        worst(&series(&["tracked_resources"])),
        worst(&series(&["request_heap_entries"])),
    );
    let crossed = mib(grown(&budget, &["upload_bytes_total"]));
    println!(
        "      uploads: {:.0} resources, {crossed:.1} MiB crossed to the GPU, {:.2} s uploading; {:.1} MiB a drawn frame",
        grown(&budget, &["uploads_total"]),
        grown(&budget, &["frame_upload_micros_sum"]) / 1e6,
        if drawn > 0 {
            crossed / drawn as f64
        } else {
            0.0
        },
    );
    if let Some(last) = states.last() {
        let m = &last["metrics"];
        println!(
            "      loads started {}, completed {}, cancelled {}; store bytes fetched {:.1} MiB; tiles selected at the end {}; resident at the end {:.1} MiB",
            m["loads_started"],
            m["loads_completed"],
            m["loads_cancelled"],
            mib(sum(&m["store_bytes_fetched"])),
            m["tiles_selected"],
            mib(sum(&m["resident_bytes"])),
        );
    }

    // The run in ten windows: whether the work stops once the view does.
    println!("   over the run, in ten windows");
    println!(
        "      {:>7} {:>7} {:>6} {:>7} {:>9} {:>6} {:>8} {:>7} {:>9} {:>10} {:>9}",
        "until s",
        "alt m",
        "starts",
        "uploads",
        "MiB to GPU",
        "evict",
        "released",
        "cancels",
        "under need",
        "decide ms",
        "converged",
    );
    let pairs: Vec<(&Value, &Value)> = budget.iter().zip(&states).collect();
    let size = pairs.len().div_ceil(10).max(1);
    for chunk in pairs.chunks(size) {
        let steps: Vec<Value> = chunk.iter().map(|(b, _)| (*b).clone()).collect();
        let under = steps
            .iter()
            .map(|b| sum(&b["under_need_tiles"]) + sum(&b["underdraped_tiles"]))
            .fold(0.0, f64::max);
        let Some((_, state)) = chunk.last() else {
            continue;
        };
        println!(
            "      {:>7.1} {:>7.0} {:>6.0} {:>7.0} {:>9.1} {:>6.0} {:>8.0} {:>7.0} {:>9.0} {:>10.1} {:>6}/{}",
            sum(&state["seconds"]),
            sum(at(state, &["view", "altitude"])),
            grown(&steps, &["starts_total"]),
            grown(&steps, &["uploads_total"]),
            mib(grown(&steps, &["upload_bytes_total"])),
            grown(&steps, &["evictions_total"]),
            grown(&steps, &["releases_total"]),
            grown(&steps, &["cancels_total"]),
            under,
            grown(&steps, &["decide_micros_sum"]) / 1e3,
            steps.iter().filter(|b| b["converged"] == true).count(),
            steps.len(),
        );
    }

    // The same windows by class: where the loads come from, what the class
    // holds at the window's end, what waits behind it.
    println!("   the same windows, terrain mesh then drape");
    println!(
        "      {:>7}   {:>11} {:>7} {:>8} {:>6} {:>11}   {:>11} {:>7} {:>8} {:>6} {:>11}",
        "until s",
        "starts l+n",
        "uploads",
        "held MiB",
        "evict",
        "queue n/p",
        "starts l+n",
        "uploads",
        "held MiB",
        "evict",
        "queue n/p",
    );
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    for chunk in pairs.chunks(size) {
        let steps: Vec<Value> = chunk.iter().map(|(b, _)| (*b).clone()).collect();
        let Some((last, state)) = chunk.last() else {
            continue;
        };
        print!("      {:>7.1}", sum(&state["seconds"]));
        for class in [0usize, 2] {
            let started = |k: usize| growth(&steps, |b| n(&b["starts_total"][class][k]));
            print!(
                "   {:>5.0}+{:<5.0} {:>7.0} {:>8.1} {:>6.0} {:>5.0}/{:<5.0}",
                started(0),
                started(1),
                grown_of(&steps, "uploads_total", class),
                mib(sum(&last["bytes"][class])),
                growth(&steps, |b| sum(&b["evictions_total"][class])),
                n(&last["queued"][class][0]),
                n(&last["queued"][class][1]),
            );
        }
        println!();
    }
    by_level(&budget);
    Ok(())
}

/// What is asked for ahead of the view, and every level of the terrain
/// meshes and of the drapes: what the view draws there, what the class
/// holds, what waits as a preload, and the starts, releases and evictions
/// over the run and over its last third — a view long served by then. A
/// floor of reachable ground spreads over the levels; a refresh sits at the
/// view's. Printed when the log carries the levels (`levels`,
/// `asked_ahead`).
fn by_level(budget: &[Value]) {
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    let Some(last) = budget.last() else {
        return;
    };
    if last["levels"].is_null() {
        return;
    }
    println!("   asked for ahead of the view (tiles)");
    for kind in [
        "predicted",
        "reachable",
        "room",
        "gap_milli",
        "within_reach",
    ] {
        let of = |b: &Value| n(&b["asked_ahead"][kind]);
        let worst = budget.iter().map(of).fold(0.0, f64::max);
        let mean = budget.iter().map(of).sum::<f64>() / budget.len().max(1) as f64;
        println!(
            "      {kind}: worst {worst:.0}, mean {mean:.1}, {:.0} at the end",
            of(last)
        );
    }
    let late = &budget[budget.len() - budget.len().div_ceil(3)..];
    for (class, name) in [(0usize, "terrain mesh"), (2, "drape")] {
        println!("   {name} by level; starts, releases and evictions over the run, then over its last third");
        println!(
            "      {:>5} {:>5} {:>5} {:>11} {:>7} {:>8} {:>6}   {:>7} {:>8} {:>6}",
            "level",
            "drawn",
            "held",
            "queue worst",
            "starts",
            "released",
            "evict",
            "starts",
            "released",
            "evict",
        );
        let levels = last["levels"]["gpu_tiles"][class]
            .as_array()
            .map_or(0, Vec::len);
        for level in 0..levels {
            let event = |steps: &[Value], k: usize| {
                growth(steps, |b| n(&b["levels"]["events_total"][class][level][k]))
            };
            let evicted = |steps: &[Value]| {
                growth(steps, |b| n(&b["levels"]["evictions_total"][class][level]))
            };
            let queue = budget
                .iter()
                .map(|b| n(&b["levels"]["queued"][class][level][1]))
                .fold(0.0, f64::max);
            let row = [
                n(&last["levels"]["drawn"][class][level]),
                n(&last["levels"]["gpu_tiles"][class][level]),
                queue,
                event(budget, 0),
                event(budget, 3),
                evicted(budget),
                event(late, 0),
                event(late, 3),
                evicted(late),
            ];
            if row.iter().all(|x| *x == 0.0) {
                continue;
            }
            println!(
                "      {level:>5} {:>5.0} {:>5.0} {:>11.0} {:>7.0} {:>8.0} {:>6.0}   {:>7.0} {:>8.0} {:>6.0}",
                row[0], row[1], row[2], row[3], row[4], row[5], row[6], row[7], row[8],
            );
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Err("usage: tuile-session-stats [--dump | --lines <topic>] <log.mcap>…".into());
    }
    let dumping = args.iter().any(|a| a == "--dump");
    let topic = args
        .iter()
        .position(|a| a == "--lines")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let paths = args
        .iter()
        .filter(|a| !a.starts_with("--") && Some(*a) != topic.as_ref());
    for path in paths {
        match (&topic, dumping) {
            (Some(topic), _) => lines(path, topic)?,
            (None, true) => dump(path)?,
            (None, false) => report(path)?,
        }
    }
    Ok(())
}
