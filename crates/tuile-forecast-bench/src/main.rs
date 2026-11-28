// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The forecast's validation bench
//! (`docs/explorations/budget-preload-by-expected-value.md` §7bis): each
//! trajectory flown frame by frame through the camera's predictor, and at
//! each evaluated frame and horizon `τ`, the poses it predicts for `t + τ`
//! set against the pose that came then.
//!
//! ```text
//! cargo run --release -p tuile-forecast-bench -- --out <dir> [--paths <dir>]
//! ```
//!
//! `--paths` is a directory of recorded camera paths, one per file, a line
//! a video frame (`camera.ele,camera.lon,camera.lat,…,camera.heading,
//! camera.pitch` columns; degrees and radians, pitch negative below the
//! horizon), read as 30 frames a second. They are inputs, never written.
//!
//! Two predictors, on the same frames:
//!
//! - **before** — the forecast as #282 sent it: the motion model's mean
//!   alone, at each horizon, only while the camera moves, weighing the
//!   model's survival `e^(−τ/λ)`;
//! - **after** — the fan ([`tuile_camera::forecast`]): every pose of the
//!   predictive distribution, a still camera's included, as views ahead
//!   of the present one in its own pass: a pose's tiles are those its bit
//!   marks.
//!
//! Measured, per trajectory, horizon and predictor:
//!
//! - **log-likelihood** of the real pose under the predicted distribution
//!   (a Gaussian per pose, diagonal over the five channels, a mixture over
//!   the fan), and **NIS** (`Σ (e/σ)²`; 5 for a calibrated Gaussian over
//!   five channels) of the real pose against the mean (before) or the
//!   likeliest pose (after);
//! - **weighted recall**: of the tiles the view really selects at `t + τ`,
//!   the share predicted, each counted by its predicted probability (the
//!   sum of the weights of the poses that select it, at most 1); and plain
//!   **coverage** (predicted at all);
//! - **unused**: the share of the predicted tiles the view never selects
//!   then, plain and weighted;
//! - the **time** one predictor frame takes, and what a whole step costs
//!   in milliseconds: the present pass alone against the one pass that
//!   carries the views ahead (`traverse_ahead`), with the tiles each visits.
//!
//! The globe is a full quadtree of terrain to level 18, everything resident
//! (the selection is the geometry's, not the network's). Writes
//! `forecast.mcap` (every evaluation: the poses predicted, their weights, the
//! pose that came), `evaluations.parquet` and `summary.parquet`, and prints
//! the summary.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use arrow_array::{ArrayRef, Float64Array, RecordBatch, StringArray, UInt64Array};
use arrow_schema::{DataType, Field, Schema};
use tuile_camera::predict::{offset, Future, Pose, PredictConfig, Predictor};
use tuile_core::budget::Micros;
use tuile_core::geo::Geodetic;
use tuile_core::source::TileId;
use tuile_core::traversal::{
    traverse_ahead, traverse_with, AheadNeeds, Config, NearestContent, Residency, TraversalOutput,
    ViewState,
};
use tuile_terrain::{LayerJson, TerrainTree};

const EARTH_RADIUS: f64 = 6_371_000.0;
const FOVY: f64 = 35.0 * PI / 180.0;
const VIEWPORT: glam::DVec2 = glam::DVec2::new(1920.0, 1080.0);
/// Every tile resident: the selection is the geometry's alone.
struct Everything;
impl Residency for Everything {
    fn is_resident(&self, _: TileId) -> bool {
        true
    }
}

/// A trajectory: a camera pose per frame, `dt` apart.
struct Trajectory {
    name: String,
    dt: f64,
    poses: Vec<Pose>,
    /// Every how many frames an evaluation is made.
    every: usize,
}

fn deg(v: f64) -> f64 {
    v.to_radians()
}

/// The scripted gestures: each a still start, the gesture, a still end.
fn scripted() -> Vec<Trajectory> {
    let dt = 1.0 / 60.0;
    let start = Geodetic {
        lon: deg(6.86),
        lat: deg(45.83),
        height: 3_000.0,
    };
    let base = Pose {
        lat: start.lat,
        lon: start.lon,
        height: 3_000.0,
        heading: 0.3,
        pitch: 0.8,
    };
    // `f(s)` the pose `s` seconds into the gesture, `len` its length,
    // one second still before and after.
    let gesture = |name: &str, len: f64, f: &dyn Fn(f64) -> Pose| {
        let n = ((len + 2.0) / dt).round() as usize;
        let poses = (0..n)
            .map(|i| {
                let t = i as f64 * dt;
                f((t - 1.0).clamp(0.0, len))
            })
            .collect();
        Trajectory {
            name: name.to_owned(),
            dt,
            poses,
            every: 6,
        }
    };
    let ease = |s: f64, len: f64| {
        let u = (s / len).clamp(0.0, 1.0);
        u * u * (3.0 - 2.0 * u)
    };
    let mut out = vec![
        gesture("still", 4.0, &|_| base),
        gesture("zoom_in", 4.0, &|s| Pose {
            height: 20_000.0 * (300.0f64 / 20_000.0).powf(ease(s, 4.0)),
            ..base
        }),
        gesture("zoom_out", 4.0, &|s| Pose {
            height: 300.0 * (20_000.0f64 / 300.0).powf(ease(s, 4.0)),
            ..base
        }),
        gesture("pan", 4.0, &|s| {
            // Two heights a second, forward.
            let d = 2.0 * 3_000.0 * 4.0 * ease(s, 4.0);
            let g = offset(start, d * 0.3f64.sin(), d * 0.3f64.cos());
            Pose {
                lat: g.lat,
                lon: g.lon,
                ..base
            }
        }),
        gesture("tilt", 3.0, &|s| Pose {
            pitch: 1.5 - 1.2 * ease(s, 3.0),
            ..base
        }),
        gesture("turn", 4.0, &|s| Pose {
            heading: (0.3 + TAU * ease(s, 4.0)).rem_euclid(TAU),
            ..base
        }),
        gesture("pole_pan", 4.0, &|s| {
            let polar = Geodetic {
                lat: deg(87.0),
                ..start
            };
            let g = offset(polar, 0.0, 2.0 * 3_000.0 * 4.0 * ease(s, 4.0));
            Pose {
                lat: g.lat.min(deg(89.9)),
                lon: g.lon,
                heading: 0.0,
                ..base
            }
        }),
    ];
    // A hand: a pan that turns, speeds up and slows down, a zoom that
    // reverses, a turn and a tilt that wander (20 s).
    let n = (20.0 / dt) as usize;
    let mut poses = Vec::with_capacity(n);
    let (mut e, mut nn, mut lh, mut h, mut p) = (0.0, 0.0, 3_000f64.ln(), 0.3, 0.8);
    for i in 0..n {
        let t = i as f64 * dt;
        let height = lh.exp();
        e += 0.8 * height * (0.9 * t).cos() * dt;
        nn += 0.8 * height * (0.7 * t).sin() * dt;
        lh += 0.5 * (0.5 * t).sin() * dt;
        h += 0.4 * (1.1 * t).cos() * dt;
        p = (p + 0.15 * (0.6 * t).sin() * dt).clamp(0.1, 1.5);
        let g = offset(start, e, nn);
        poses.push(Pose {
            lat: g.lat,
            lon: g.lon,
            height,
            heading: h.rem_euclid(TAU),
            pitch: p,
        });
    }
    out.push(Trajectory {
        name: "hand".to_owned(),
        dt,
        poses,
        every: 6,
    });
    // A mountain view: low over the Mont-Blanc massif, looking near the
    // horizon (the view that sees the most ground), flying forward and
    // turning slowly (10 s).
    let n = (10.0 / dt) as usize;
    let mut poses = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f64 * dt;
        let heading = 0.3 + 0.15 * t;
        let d = 120.0 * t;
        let g = offset(start, d * heading.sin(), d * heading.cos());
        poses.push(Pose {
            lat: g.lat,
            lon: g.lon,
            height: 2_500.0,
            heading: heading.rem_euclid(TAU),
            pitch: 0.12,
        });
    }
    out.push(Trajectory {
        name: "mountain".to_owned(),
        dt,
        poses,
        every: 6,
    });
    out
}

/// A recorded path: `camera.*` columns, a line a frame at 30 frames a
/// second.
fn recorded(path: &Path) -> Option<Trajectory> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next()?.split(',').collect();
    let col = |name: &str| header.iter().position(|h| *h == name);
    let (ele, lon, lat, heading, pitch) = (
        col("camera.ele")?,
        col("camera.lon")?,
        col("camera.lat")?,
        col("camera.heading")?,
        col("camera.pitch")?,
    );
    let mut poses = Vec::new();
    for line in lines {
        let f: Vec<&str> = line.split(',').collect();
        let num = |i: usize| f.get(i).and_then(|v| v.trim().parse::<f64>().ok());
        let (Some(e), Some(lo), Some(la), Some(hd), Some(pt)) =
            (num(ele), num(lon), num(lat), num(heading), num(pitch))
        else {
            continue;
        };
        poses.push(Pose {
            lat: deg(la),
            lon: deg(lo),
            height: e.max(1.0),
            heading: hd.rem_euclid(TAU),
            pitch: (-pt).clamp(0.0, FRAC_PI_2),
        });
    }
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    // The file names are not ASCII: the trajectory is named by its index
    // and length, its file kept in the trace.
    Some(Trajectory {
        name: format!("recorded:{stem}"),
        dt: 1.0 / 30.0,
        poses,
        every: 15,
    })
}

/// The globe: a geographic quadtree to level 18, every tile available.
fn globe() -> TerrainTree {
    let max = 18u32;
    let available: Vec<String> = (0..=max)
        .map(|l| {
            format!(
                r#"[{{"startX":0,"startY":0,"endX":{},"endY":{}}}]"#,
                (2u64 << l) - 1,
                (1u64 << l) - 1
            )
        })
        .collect();
    let json = format!(
        r#"{{"format":"quantized-mesh-1.0","scheme":"tms","projection":"EPSG:4326","tiles":["{{z}}/{{x}}/{{y}}.terrain"],"maxzoom":{max},"available":[{}]}}"#,
        available.join(",")
    );
    TerrainTree::new(LayerJson::from_slice(json.as_bytes()).expect("a layer"))
}

fn view_of(pose: &Pose) -> ViewState {
    pose.camera(FOVY).view_state(VIEWPORT)
}

fn wrap_pi(a: f64) -> f64 {
    (a + PI).rem_euclid(TAU) - PI
}

/// The real pose's error from a predicted one, per channel: east and north
/// metres, log-height, heading and pitch.
fn error(truth: &Pose, at: &Pose) -> [f64; 5] {
    let mid = 0.5 * (truth.lat + at.lat);
    [
        wrap_pi(truth.lon - at.lon) * EARTH_RADIUS * mid.cos(),
        (truth.lat - at.lat) * EARTH_RADIUS,
        truth.height.max(1.0).ln() - at.height.max(1.0).ln(),
        wrap_pi(truth.heading - at.heading),
        truth.pitch - at.pitch,
    ]
}

/// The floor of a channel's σ: the model's measurement noise.
fn floored(sigma: [f64; 5], height: f64) -> [f64; 5] {
    let g = 1e-3 * height.max(1.0);
    [
        sigma[0].max(g),
        sigma[1].max(g),
        sigma[2].max(1e-3),
        sigma[3].max(1e-3),
        sigma[4].max(1e-3),
    ]
}

/// `(NIS, log-density)` of the error `e` under `N(0, diag σ²)`.
fn gaussian(e: [f64; 5], s: [f64; 5]) -> (f64, f64) {
    let mut nis = 0.0;
    let mut ll = 0.0;
    for i in 0..5 {
        let z = e[i] / s[i];
        nis += z * z;
        ll += -0.5 * z * z - s[i].ln() - 0.5 * (2.0 * PI).ln();
    }
    (nis, ll)
}

/// One evaluation: a frame, a horizon, a predictor.
#[derive(Clone, Default)]
struct Eval {
    trajectory: String,
    predictor: &'static str,
    t: f64,
    horizon_ms: u64,
    poses: u64,
    nis: f64,
    ll: f64,
    recall_w: f64,
    coverage: f64,
    unused: f64,
    unused_w: f64,
    selected: u64,
    predicted: u64,
}

/// How a prediction's tiles meet the tiles selected: weighted recall,
/// coverage, unused, weighted unused.
fn meet(p: &BTreeMap<TileId, f64>, selected: &HashSet<TileId>) -> (f64, f64, f64, f64) {
    let n = selected.len().max(1) as f64;
    let recall_w: f64 = selected
        .iter()
        .map(|t| p.get(t).copied().unwrap_or(0.0))
        .sum::<f64>()
        / n;
    let coverage = selected.iter().filter(|t| p.contains_key(t)).count() as f64 / n;
    let unused = p.keys().filter(|t| !selected.contains(t)).count() as f64 / p.len().max(1) as f64;
    let total: f64 = p.values().sum();
    let unused_w = if total > 0.0 {
        p.iter()
            .filter(|(t, _)| !selected.contains(t))
            .map(|(_, w)| w)
            .sum::<f64>()
            / total
    } else {
        0.0
    };
    (recall_w, coverage, unused, unused_w)
}

/// The tiles a view selects, from scratch.
fn select(tree: &TerrainTree, view: &ViewState, config: &Config) -> HashSet<TileId> {
    let mut out = TraversalOutput::default();
    traverse_with(
        tree,
        &Everything,
        std::slice::from_ref(view),
        config,
        0,
        &HashSet::new(),
        &HashSet::new(),
        &mut NearestContent::default(),
        &mut out,
    );
    out.selected.iter().map(|(t, _)| *t).collect()
}

struct Writer {
    mcap: mcap::Writer<BufWriter<std::fs::File>>,
    channel: u16,
    sequence: u32,
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut out, mut paths) = (PathBuf::from("forecast-bench"), None::<PathBuf>);
    let (mut calibrating, mut query) = (false, String::new());
    while let Some(a) = args.next() {
        match a.as_str() {
            "--out" => out = PathBuf::from(args.next().expect("--out <dir>")),
            "--paths" => paths = Some(PathBuf::from(args.next().expect("--paths <dir>"))),
            "--calibrate" => calibrating = true,
            "--query" => query = args.next().expect("--query <prediction query>"),
            other => {
                eprintln!(
                    "unknown argument {other:?}: --out <dir> [--paths <dir>] [--calibrate] [--query <q>]"
                );
                std::process::exit(2);
            }
        }
    }
    let after_config = PredictConfig::default()
        .with_query(&query)
        .expect("a valid prediction query");
    std::fs::create_dir_all(&out).expect("the output directory");
    let mut trajectories = scripted();
    if let Some(dir) = paths {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .expect("the paths directory")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for (i, f) in files.iter().enumerate() {
            if let Some(mut t) = recorded(f) {
                if t.poses.len() > 30 {
                    t.name = format!("recorded_{}_{}f", i + 1, t.poses.len());
                    eprintln!("{}: {}", t.name, f.display());
                    trajectories.push(t);
                }
            }
        }
    }
    if calibrating {
        calibrate(&trajectories);
        return;
    }
    eprintln!("after: {}", after_config.to_query());
    let tree = globe();
    let config = Config::interactive_globe();
    let file = std::fs::File::create(out.join("forecast.mcap")).expect("forecast.mcap");
    let mut mcap = mcap::Writer::new(BufWriter::new(file)).expect("an mcap writer");
    let schema = mcap
        .add_schema("forecast.Evaluation", "jsonschema", br#"{"type":"object"}"#)
        .expect("a schema");
    let channel = mcap
        .add_channel(schema, "forecast/evaluation", "json", &BTreeMap::new())
        .expect("a channel");
    let mut w = Writer {
        mcap,
        channel,
        sequence: 0,
    };
    let mut evals: Vec<Eval> = Vec::new();
    let mut timings: BTreeMap<String, (Vec<f64>, u64, u64, u64)> = BTreeMap::new();
    let mut clock_ns: u64 = 0;
    let mut costs: Vec<Cost> = Vec::new();
    for traj in &trajectories {
        let c = after_config.clone();
        let horizons = c.horizons_s.clone();
        let laplace = c.laplace_s;
        let mut predictor = Predictor::new(c);
        // #282's numbers, the filter's noise included, for the mean alone.
        let mut before_p = Predictor::new(before_config());
        let mut truth_cache: HashMap<usize, HashSet<TileId>> = HashMap::new();
        let mut micros = Vec::new();
        let (mut walked, mut conflated, mut visited) = (0u64, 0u64, 0u64);
        // Milliseconds, per evaluated frame: the present pass alone, and the
        // whole step (predictor, and the one pass with the views ahead).
        let (mut present_ms, mut step_ms) = (Vec::new(), Vec::new());
        // Tiles the present pass visits alone, those the views ahead visit
        // past its frontier, and the views ahead's tests.
        let (mut present_visits, mut ahead_visits, mut tests) = (0u64, 0u64, 0u64);
        // The same with three views ahead: the likeliest pose of each
        // horizon (what the cost is with a few views, not the whole fan).
        let (mut few_ms, mut few_visits, mut few_tests) = (Vec::new(), 0u64, 0u64);
        let n = traj.poses.len();
        for i in 0..n {
            let t = i as f64 * traj.dt;
            let pose = traj.poses[i];
            let camera = pose.camera(FOVY);
            let started = Instant::now();
            let predicted = predictor.frame(t, &camera, Future::Interactive);
            micros.push(started.elapsed().as_secs_f64() * 1e6);
            before_p.frame(t, &camera, Future::Interactive);
            if i % traj.every != 0 {
                continue;
            }
            // The present pass alone (the reference), then the one pass
            // with the views ahead: what it draws must be the same.
            let present = [camera.view_state(VIEWPORT)];
            let mut alone = TraversalOutput::default();
            let present_started = Instant::now();
            traverse_with(
                &tree,
                &Everything,
                &present,
                &config,
                0,
                &HashSet::new(),
                &HashSet::new(),
                &mut NearestContent::default(),
                &mut alone,
            );
            present_ms.push(present_started.elapsed().as_secs_f64() * 1e3);
            let ahead: Vec<ViewState> = predicted
                .iter()
                .map(|p| p.camera.view_state(VIEWPORT))
                .collect();
            let (mut present_out, mut needs) = (TraversalOutput::default(), AheadNeeds::default());
            let step_started = Instant::now();
            traverse_ahead(
                &tree,
                &Everything,
                &present,
                &ahead,
                0,
                &config,
                0,
                &HashSet::new(),
                &HashSet::new(),
                &mut NearestContent::default(),
                &mut present_out,
                &mut needs,
            );
            step_ms.push(step_started.elapsed().as_secs_f64() * 1e3 + micros[i] * 1e-3);
            assert_eq!(
                present_out.selected, alone.selected,
                "the views ahead changed what is drawn"
            );
            let mut likeliest: Vec<(Micros, u16, ViewState)> = Vec::new();
            for (p, v) in predicted.iter().zip(&ahead) {
                match likeliest.iter_mut().find(|(at, _, _)| *at == p.at) {
                    Some(l) if l.1 < p.weight_permille => *l = (p.at, p.weight_permille, *v),
                    Some(_) => {}
                    None => likeliest.push((p.at, p.weight_permille, *v)),
                }
            }
            let few: Vec<ViewState> = likeliest.iter().map(|l| l.2).collect();
            let (mut few_out, mut few_needs) = (TraversalOutput::default(), AheadNeeds::default());
            let few_started = Instant::now();
            traverse_ahead(
                &tree,
                &Everything,
                &present,
                &few,
                0,
                &config,
                0,
                &HashSet::new(),
                &HashSet::new(),
                &mut NearestContent::default(),
                &mut few_out,
                &mut few_needs,
            );
            few_ms.push(few_started.elapsed().as_secs_f64() * 1e3 + micros[i] * 1e-3);
            few_visits += u64::from(few_needs.visited);
            few_tests += few_needs.tests;
            walked += 1;
            conflated += needs.tests;
            visited += u64::from(present_out.stats.visited) + u64::from(needs.visited);
            present_visits += u64::from(alone.stats.visited);
            ahead_visits += u64::from(needs.visited);
            tests += needs.tests;
            // Each pose's tiles: those whose mask holds its bit.
            let results: Vec<(Micros, Vec<TileId>, bool)> = predicted
                .iter()
                .enumerate()
                .map(|(k, p)| {
                    let tiles = if k < 64 {
                        needs
                            .tiles
                            .iter()
                            .filter(|(_, m)| m & (1 << k) != 0)
                            .map(|(t, _)| *t)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    (p.at, tiles, needs.truncated)
                })
                .collect();
            let model = predictor.model();
            let model_282 = before_p.model();
            for tau in &horizons {
                let k = (tau / traj.dt).round() as usize;
                if i + k >= n {
                    continue;
                }
                let truth = traj.poses[i + k];
                let selected = truth_cache
                    .entry(i + k)
                    .or_insert_with(|| select(&tree, &view_of(&truth), &config))
                    .clone();
                let at = Micros((tau * 1e6).round() as u64);
                let ms = at.0 / 1000;
                // Before: the mean alone, while moving, at the survival.
                let mut before = Eval {
                    trajectory: traj.name.clone(),
                    predictor: "before",
                    t,
                    horizon_ms: ms,
                    selected: selected.len() as u64,
                    ..Eval::default()
                };
                if let Some((mean, sigma)) = model_282.predict(*tau) {
                    let (nis, ll) = gaussian(error(&truth, &mean), floored(sigma, mean.height));
                    before.nis = nis;
                    before.ll = ll;
                    let mut p = BTreeMap::new();
                    if model_282.moving() {
                        before.poses = 1;
                        let keep = (-tau / laplace).exp();
                        for tile in select(&tree, &view_of(&mean), &config) {
                            p.insert(tile, keep);
                        }
                    }
                    let (a, b, c2, d) = meet(&p, &selected);
                    before.recall_w = a;
                    before.coverage = b;
                    before.unused = c2;
                    before.unused_w = d;
                    before.predicted = p.len() as u64;
                }
                // After: the fan.
                let mut after = Eval {
                    trajectory: traj.name.clone(),
                    predictor: "after",
                    t,
                    horizon_ms: ms,
                    selected: selected.len() as u64,
                    ..Eval::default()
                };
                let fan = model.fan(*tau).unwrap_or_default();
                let (mut mix, mut best) = (0.0f64, (f64::NEG_INFINITY, 0.0));
                for (fp, at_pose) in &fan {
                    let (nis, ll) =
                        gaussian(error(&truth, at_pose), floored(fp.sigma, at_pose.height));
                    if fp.weight > 0.0 {
                        let l = fp.weight.ln() + ll;
                        mix += l.exp();
                        if l > best.0 {
                            best = (l, nis);
                        }
                    }
                }
                after.ll = if mix > 0.0 { mix.ln() } else { best.0 };
                after.nis = best.1;
                let mut p: BTreeMap<TileId, f64> = BTreeMap::new();
                let mut json_poses = Vec::new();
                for (pp, (due, tiles, truncated)) in predicted.iter().zip(&results) {
                    if *due != at {
                        continue;
                    }
                    after.poses += 1;
                    let w = f64::from(pp.weight_permille) / 1000.0;
                    if !truncated {
                        for t in tiles {
                            let e = p.entry(*t).or_insert(0.0);
                            *e = (*e + w).min(1.0);
                        }
                    }
                    json_poses.push(serde_json::json!({
                        "motion": pp.motion,
                        "weight_permille": pp.weight_permille,
                        "lat": pp.pose.lat, "lon": pp.pose.lon, "height": pp.pose.height,
                        "heading": pp.pose.heading, "pitch": pp.pose.pitch,
                        "sigma": pp.sigma, "tiles": tiles.len(), "truncated": truncated,
                    }));
                }
                let (a, b, c2, d) = meet(&p, &selected);
                after.recall_w = a;
                after.coverage = b;
                after.unused = c2;
                after.unused_w = d;
                after.predicted = p.len() as u64;
                let msg = serde_json::json!({
                    "trajectory": traj.name, "t": t, "horizon_ms": ms,
                    "truth": {"lat": truth.lat, "lon": truth.lon, "height": truth.height,
                              "heading": truth.heading, "pitch": truth.pitch},
                    "selected": selected.len(),
                    "before": {"nis": before.nis, "ll": before.ll, "recall_w": before.recall_w,
                               "coverage": before.coverage, "unused": before.unused},
                    "after": {"nis": after.nis, "ll": after.ll, "recall_w": after.recall_w,
                              "coverage": after.coverage, "unused": after.unused},
                    "poses": json_poses,
                });
                clock_ns += 1_000_000;
                w.mcap
                    .write_to_known_channel(
                        &mcap::records::MessageHeader {
                            channel_id: w.channel,
                            sequence: w.sequence,
                            log_time: clock_ns,
                            publish_time: clock_ns,
                        },
                        msg.to_string().as_bytes(),
                    )
                    .expect("a message");
                w.sequence += 1;
                evals.push(before);
                evals.push(after);
            }
        }
        timings.insert(traj.name.clone(), (micros, walked, conflated, visited));
        costs.push(Cost {
            name: traj.name.clone(),
            present_ms,
            step_ms,
            present_visits,
            ahead_visits,
            tests,
            few_ms,
            few_visits,
            few_tests,
        });
    }
    w.mcap.finish().expect("the mcap closed");
    write_parquet(&out.join("evaluations.parquet"), &evals);
    let summary = summarise(&evals, &timings);
    write_summary(&out.join("summary.parquet"), &summary);
    print_summary(&summary);
    print_costs(&out.join("cost.parquet"), &costs);
}

/// What a trajectory's steps cost.
struct Cost {
    name: String,
    /// The present pass alone, ms, per evaluated frame.
    present_ms: Vec<f64>,
    /// The whole step: the predictor and the one pass with the views
    /// ahead, ms.
    step_ms: Vec<f64>,
    present_visits: u64,
    /// Tiles the views ahead visit past the present frontier.
    ahead_visits: u64,
    /// The views ahead's view tests.
    tests: u64,
    /// The step with three views ahead (the likeliest of each horizon).
    few_ms: Vec<f64>,
    few_visits: u64,
    few_tests: u64,
}

/// What a step costs, in milliseconds: the present pass alone, and the
/// whole step with the views ahead in the same pass; the tiles each
/// visits and the views ahead's tests. Printed and written as Parquet.
fn print_costs(path: &Path, costs: &[Cost]) {
    struct Row {
        name: String,
        q: [f64; 4],
        few: [f64; 2],
        few_visits: u64,
        few_tests: u64,
        present_visits: u64,
        ahead_visits: u64,
        tests: u64,
        n: u64,
    }
    let row = |name: &str, group: &[&Cost]| {
        let mut p: Vec<f64> = group
            .iter()
            .flat_map(|c| c.present_ms.iter().copied())
            .collect();
        let mut s: Vec<f64> = group
            .iter()
            .flat_map(|c| c.step_ms.iter().copied())
            .collect();
        let mut f: Vec<f64> = group
            .iter()
            .flat_map(|c| c.few_ms.iter().copied())
            .collect();
        Row {
            name: name.to_owned(),
            q: [
                quantile(&mut p, 0.5),
                quantile(&mut p, 0.99),
                quantile(&mut s, 0.5),
                quantile(&mut s, 0.99),
            ],
            few: [quantile(&mut f, 0.5), quantile(&mut f, 0.99)],
            few_visits: group.iter().map(|c| c.few_visits).sum(),
            few_tests: group.iter().map(|c| c.few_tests).sum(),
            present_visits: group.iter().map(|c| c.present_visits).sum(),
            ahead_visits: group.iter().map(|c| c.ahead_visits).sum(),
            tests: group.iter().map(|c| c.tests).sum(),
            n: group.iter().map(|c| c.present_ms.len() as u64).sum(),
        }
    };
    let mut rows: Vec<Row> = costs.iter().map(|c| row(&c.name, &[c])).collect();
    let recorded: Vec<&Cost> = costs
        .iter()
        .filter(|c| c.name.starts_with("recorded"))
        .collect();
    rows.push(row("recorded (all six)", &recorded));
    rows.push(row("all", &costs.iter().collect::<Vec<_>>()));
    println!();
    println!(
        "| trajectory | present alone ms p50 | p99 | present + ahead ms p50 | p99 | p50 overhead | p99 overhead | visits / pass, present | + ahead past its frontier | ahead tests / tile visited |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|");
    let mut few_table = Vec::new();
    for r in &rows {
        let n = r.n.max(1) as f64;
        let union = (r.present_visits + r.ahead_visits) as f64;
        println!(
            "| {} | {:.2} | {:.2} | {:.2} | {:.2} | {:+.0} % | {:+.0} % | {:.0} | {:.0} | {:.1} |",
            r.name,
            r.q[0],
            r.q[1],
            r.q[2],
            r.q[3],
            100.0 * (r.q[2] / r.q[0] - 1.0),
            100.0 * (r.q[3] / r.q[1] - 1.0),
            r.present_visits as f64 / n,
            r.ahead_visits as f64 / n,
            r.tests as f64 / union.max(1.0),
        );
        few_table.push(format!(
            "| {} | {:.2} | {:.2} | {:.2} | {:.2} | {:+.0} % | {:+.0} % | {:.0} | {:.1} |",
            r.name,
            r.q[0],
            r.q[1],
            r.few[0],
            r.few[1],
            100.0 * (r.few[0] / r.q[0] - 1.0),
            100.0 * (r.few[1] / r.q[1] - 1.0),
            r.few_visits as f64 / n,
            r.few_tests as f64 / (r.present_visits + r.few_visits).max(1) as f64,
        ));
    }
    println!();
    println!(
        "| trajectory (3 views ahead) | present alone ms p50 | p99 | present + 3 ms p50 | p99 | p50 overhead | p99 overhead | + ahead past its frontier | ahead tests / tile visited |"
    );
    println!("|---|---|---|---|---|---|---|---|---|");
    for l in &few_table {
        println!("{l}");
    }
    let x = |f: &dyn Fn(&Row) -> f64| -> ArrayRef {
        Arc::new(Float64Array::from(rows.iter().map(f).collect::<Vec<_>>()))
    };
    let u = |f: &dyn Fn(&Row) -> u64| -> ArrayRef {
        Arc::new(UInt64Array::from(rows.iter().map(f).collect::<Vec<_>>()))
    };
    let (schema, b) = batch(vec![
        (
            "trajectory",
            Arc::new(StringArray::from(
                rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
            )) as ArrayRef,
        ),
        ("present_ms_p50", x(&|r| r.q[0])),
        ("present_ms_p99", x(&|r| r.q[1])),
        ("step_ms_p50", x(&|r| r.q[2])),
        ("step_ms_p99", x(&|r| r.q[3])),
        ("present_visits", u(&|r| r.present_visits)),
        ("ahead_visits", u(&|r| r.ahead_visits)),
        ("ahead_tests", u(&|r| r.tests)),
        ("passes", u(&|r| r.n)),
        ("few_ms_p50", x(&|r| r.few[0])),
        ("few_ms_p99", x(&|r| r.few[1])),
        ("few_visits", u(&|r| r.few_visits)),
        ("few_tests", u(&|r| r.few_tests)),
    ]);
    write(path, schema, &b);
}

/// #282's numbers: the filter's noise as it shipped.
fn before_config() -> PredictConfig {
    PredictConfig::default()
        .with_query("q_ground=0.5&q_log_height=0.5&q_angle=0.5")
        .expect("valid")
}

/// The real pose's log-density under a configuration's fan at `tau`, and
/// its NIS against the mean: `(log-likelihood, NIS)`.
fn scored(
    model: &tuile_camera::predict::MotionModel,
    tau: f64,
    truth: &Pose,
) -> Option<(f64, f64)> {
    let (mean, sigma) = model.predict(tau)?;
    let (nis, _) = gaussian(error(truth, &mean), floored(sigma, mean.height));
    let mut mix = 0.0f64;
    let mut best = f64::NEG_INFINITY;
    for (fp, at) in model.fan(tau)? {
        if fp.weight > 0.0 {
            let (_, ll) = gaussian(error(truth, &at), floored(fp.sigma, at.height));
            let l = fp.weight.ln() + ll;
            mix += l.exp();
            best = best.max(l);
        }
    }
    Some((if mix > 0.0 { mix.ln() } else { best }, nis))
}

/// The numbers searched: the filter's noise and the gestures' widths, each
/// scaled from the defaults, and the middle bin's mass. Printed, best
/// log-likelihood first, by the mean of the scripted and the recorded
/// groups' means. No traversal: the distribution only.
fn calibrate(trajectories: &[Trajectory]) {
    let d = PredictConfig::default();
    let mut rows = Vec::new();
    for q in [10.0, 1.0, 0.1, 0.01] {
        for wscale in [10.0, 3.0, 1.0, 0.3] {
            for centre in [0.8, 0.95] {
                let c = PredictConfig {
                    q_ground_per_height: d.q_ground_per_height * q,
                    q_log_height: d.q_log_height * q,
                    q_angle: d.q_angle * q,
                    fan_zoom_per_sqrt_s: d.fan_zoom_per_sqrt_s * wscale,
                    fan_turn_per_sqrt_s: d.fan_turn_per_sqrt_s * wscale,
                    fan_tilt_per_sqrt_s: d.fan_tilt_per_sqrt_s * wscale,
                    fan_pan_heights_per_sqrt_s: d.fan_pan_heights_per_sqrt_s * wscale,
                    fan_centre_mass: centre,
                    ..d.clone()
                };
                // (ll, nis, n) per group, per horizon.
                let mut acc = [[(0.0f64, 0.0f64, 0u64); 3]; 2];
                for traj in trajectories {
                    let g = usize::from(traj.name.starts_with("recorded"));
                    let mut p = Predictor::new(c.clone());
                    for i in 0..traj.poses.len() {
                        let t = i as f64 * traj.dt;
                        p.frame(t, &traj.poses[i].camera(FOVY), Future::Interactive);
                        if i % traj.every != 0 {
                            continue;
                        }
                        for (h, tau) in c.horizons_s.iter().enumerate().take(3) {
                            let k = (tau / traj.dt).round() as usize;
                            if i + k >= traj.poses.len() {
                                continue;
                            }
                            if let Some((ll, nis)) = scored(p.model(), *tau, &traj.poses[i + k]) {
                                let a = &mut acc[g][h];
                                a.0 += ll;
                                a.1 += nis;
                                a.2 += 1;
                            }
                        }
                    }
                }
                let mean = |g: usize, f: &dyn Fn((f64, f64, u64)) -> f64| {
                    (0..3)
                        .map(|h| f(acc[g][h]) / acc[g][h].2.max(1) as f64)
                        .sum::<f64>()
                        / 3.0
                };
                let ll = [mean(0, &|a| a.0), mean(1, &|a| a.0)];
                let nis = [mean(0, &|a| a.1), mean(1, &|a| a.1)];
                rows.push((0.5 * (ll[0] + ll[1]), q, wscale, centre, ll, nis));
            }
        }
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!("| q scale | width scale | centre mass | log-lik (mean) | log-lik scripted | log-lik recorded | NIS scripted | NIS recorded |");
    println!("|---|---|---|---|---|---|---|---|");
    for (m, q, w, c, ll, nis) in rows {
        println!(
            "| {q} | {w} | {c} | {m:.2} | {:.2} | {:.2} | {:.2} | {:.2} |",
            ll[0], ll[1], nis[0], nis[1]
        );
    }
}

/// One row of the summary: a trajectory (or `all`), a horizon, a predictor.
struct Row {
    trajectory: String,
    predictor: &'static str,
    horizon_ms: u64,
    n: u64,
    nis_mean: f64,
    nis_median: f64,
    ll_mean: f64,
    recall_w: f64,
    coverage: f64,
    unused: f64,
    unused_w: f64,
    poses: f64,
    frame_us_median: f64,
    frame_us_p99: f64,
    walked: u64,
    conflated: u64,
    visited: u64,
}

fn quantile(v: &mut [f64], q: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * q).round() as usize]
}

fn summarise(evals: &[Eval], timings: &BTreeMap<String, (Vec<f64>, u64, u64, u64)>) -> Vec<Row> {
    let mut keys: Vec<(String, &'static str, u64)> = Vec::new();
    for e in evals {
        for name in [e.trajectory.clone(), "all".to_owned()] {
            let k = (name, e.predictor, e.horizon_ms);
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    keys.sort();
    let all_micros: Vec<f64> = timings.values().flat_map(|t| t.0.iter().copied()).collect();
    keys.into_iter()
        .map(|(name, predictor, h)| {
            let rows: Vec<&Eval> = evals
                .iter()
                .filter(|e| {
                    (name == "all" || e.trajectory == name)
                        && e.predictor == predictor
                        && e.horizon_ms == h
                })
                .collect();
            let n = rows.len().max(1) as f64;
            let mean = |f: &dyn Fn(&Eval) -> f64| rows.iter().map(|e| f(e)).sum::<f64>() / n;
            let mut nis: Vec<f64> = rows.iter().map(|e| e.nis).collect();
            let (mut us, walked, conflated, visited) = if name == "all" {
                let (w, c, v) = timings
                    .values()
                    .fold((0, 0, 0), |a, t| (a.0 + t.1, a.1 + t.2, a.2 + t.3));
                (all_micros.clone(), w, c, v)
            } else {
                let t = &timings[&name];
                (t.0.clone(), t.1, t.2, t.3)
            };
            Row {
                trajectory: name.clone(),
                predictor,
                horizon_ms: h,
                n: rows.len() as u64,
                nis_mean: mean(&|e| e.nis),
                nis_median: quantile(&mut nis, 0.5),
                ll_mean: mean(&|e| e.ll),
                recall_w: mean(&|e| e.recall_w),
                coverage: mean(&|e| e.coverage),
                unused: mean(&|e| e.unused),
                unused_w: mean(&|e| e.unused_w),
                poses: mean(&|e| e.poses as f64),
                frame_us_median: quantile(&mut us, 0.5),
                frame_us_p99: quantile(&mut us, 0.99),
                walked,
                conflated,
                visited,
            }
        })
        .collect()
}

fn batch(columns: Vec<(&str, ArrayRef)>) -> (Arc<Schema>, RecordBatch) {
    let fields: Vec<Field> = columns
        .iter()
        .map(|(n, a)| {
            Field::new(
                *n,
                a.data_type().clone(),
                *a.data_type() == DataType::Float64,
            )
        })
        .collect();
    let schema = Arc::new(Schema::new(fields));
    let b = RecordBatch::try_new(
        Arc::clone(&schema),
        columns.into_iter().map(|(_, a)| a).collect(),
    )
    .expect("a batch");
    (schema, b)
}

fn write(path: &Path, schema: Arc<Schema>, b: &RecordBatch) {
    let file = std::fs::File::create(path).expect("a parquet file");
    let props = parquet::file::properties::WriterProperties::builder()
        .set_compression(parquet::basic::Compression::SNAPPY)
        .build();
    let mut w = parquet::arrow::ArrowWriter::try_new(file, schema, Some(props)).expect("a writer");
    w.write(b).expect("written");
    w.close().expect("closed");
}

fn write_parquet(path: &Path, evals: &[Eval]) {
    let s = |f: &dyn Fn(&Eval) -> String| -> ArrayRef {
        Arc::new(StringArray::from(evals.iter().map(f).collect::<Vec<_>>()))
    };
    let u = |f: &dyn Fn(&Eval) -> u64| -> ArrayRef {
        Arc::new(UInt64Array::from(evals.iter().map(f).collect::<Vec<_>>()))
    };
    let x = |f: &dyn Fn(&Eval) -> f64| -> ArrayRef {
        Arc::new(Float64Array::from(evals.iter().map(f).collect::<Vec<_>>()))
    };
    let (schema, b) = batch(vec![
        ("trajectory", s(&|e| e.trajectory.clone())),
        ("predictor", s(&|e| e.predictor.to_owned())),
        ("t", x(&|e| e.t)),
        ("horizon_ms", u(&|e| e.horizon_ms)),
        ("poses", u(&|e| e.poses)),
        ("nis", x(&|e| e.nis)),
        ("ll", x(&|e| e.ll)),
        ("recall_w", x(&|e| e.recall_w)),
        ("coverage", x(&|e| e.coverage)),
        ("unused", x(&|e| e.unused)),
        ("unused_w", x(&|e| e.unused_w)),
        ("selected", u(&|e| e.selected)),
        ("predicted", u(&|e| e.predicted)),
    ]);
    write(path, schema, &b);
}

fn write_summary(path: &Path, rows: &[Row]) {
    let s = |f: &dyn Fn(&Row) -> String| -> ArrayRef {
        Arc::new(StringArray::from(rows.iter().map(f).collect::<Vec<_>>()))
    };
    let u = |f: &dyn Fn(&Row) -> u64| -> ArrayRef {
        Arc::new(UInt64Array::from(rows.iter().map(f).collect::<Vec<_>>()))
    };
    let x = |f: &dyn Fn(&Row) -> f64| -> ArrayRef {
        Arc::new(Float64Array::from(rows.iter().map(f).collect::<Vec<_>>()))
    };
    let (schema, b) = batch(vec![
        ("trajectory", s(&|r| r.trajectory.clone())),
        ("predictor", s(&|r| r.predictor.to_owned())),
        ("horizon_ms", u(&|r| r.horizon_ms)),
        ("n", u(&|r| r.n)),
        ("nis_mean", x(&|r| r.nis_mean)),
        ("nis_median", x(&|r| r.nis_median)),
        ("ll_mean", x(&|r| r.ll_mean)),
        ("recall_w", x(&|r| r.recall_w)),
        ("coverage", x(&|r| r.coverage)),
        ("unused", x(&|r| r.unused)),
        ("unused_w", x(&|r| r.unused_w)),
        ("poses", x(&|r| r.poses)),
        ("frame_us_median", x(&|r| r.frame_us_median)),
        ("frame_us_p99", x(&|r| r.frame_us_p99)),
        ("walked", u(&|r| r.walked)),
        ("conflated", u(&|r| r.conflated)),
        ("visited", u(&|r| r.visited)),
    ]);
    write(path, schema, &b);
}

fn print_summary(rows: &[Row]) {
    println!(
        "| trajectory | predictor | τ ms | n | NIS mean | NIS median | log-lik | recall (P-weighted) | coverage | unused | unused (P-weighted) | poses | frame µs p50/p99 | passes/ahead tests | visited |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for r in rows {
        println!(
            "| {} | {} | {} | {} | {:.1} | {:.1} | {:.1} | {:.3} | {:.3} | {:.3} | {:.3} | {:.1} | {:.1}/{:.1} | {}/{} | {} |",
            r.trajectory,
            r.predictor,
            r.horizon_ms,
            r.n,
            r.nis_mean,
            r.nis_median,
            r.ll_mean,
            r.recall_w,
            r.coverage,
            r.unused,
            r.unused_w,
            r.poses,
            r.frame_us_median,
            r.frame_us_p99,
            r.walked,
            r.conflated,
            r.visited
        );
    }
}
