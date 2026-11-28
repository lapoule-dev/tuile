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
//! - **after** — one envelope a horizon ([`tuile_camera::predict`]): the
//!   predictive distribution as one pose and its spread, a still camera's
//!   included, in the present view's own pass (`traverse_ahead`); each
//!   tile it lists weighs the pose's weight times the chance its field
//!   holds it ([`tuile_core::pose::p_in_view`]).
//!
//! Measured, per trajectory, horizon and predictor:
//!
//! - **log-likelihood** of the real pose under the predicted distribution
//!   (a Gaussian, diagonal over the five channels), and **NIS**
//!   (`Σ (e/σ)²`; 5 for a calibrated Gaussian over five channels) of the
//!   real pose against the mean;
//! - **weighted recall**: of the tiles the view really selects at `t + τ`,
//!   the share predicted, each counted by its predicted probability (at
//!   most 1); and plain **coverage** (predicted at all) — of the
//!   prediction alone, and with the tiles the present view selects (held:
//!   counted 1), which the envelope does not list again;
//! - **unused**: the share of the predicted tiles the view never selects
//!   then, plain and weighted (the weight wasted);
//! - the **time** one predictor frame takes, and what a whole step costs
//!   in milliseconds: the present pass alone, against the predictor, the
//!   one pass carrying the envelopes and each tile's chance — with the
//!   union of the envelopes alone, and with each of them.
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
use tuile_camera::predict::{offset, Future, Pose, PosePrediction, PredictConfig, Predictor};
use tuile_core::budget::{Micros, CERTAIN};
use tuile_core::geo::Geodetic;
use tuile_core::pose::{PredictedPose, Spread};
use tuile_core::source::TileId;
use tuile_core::traversal::{
    traverse_ahead, traverse_with, AheadNeeds, Config, Envelope, NearestContent, Residency,
    TraversalOutput, ViewState,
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
    /// The same with the tiles the present view selects, counted 1.
    recall_wp: f64,
    coverage_p: f64,
    unused: f64,
    unused_w: f64,
    selected: u64,
    predicted: u64,
}

/// A pose's spread, as the core reads it.
fn spread_of(p: &PosePrediction) -> Spread {
    let [east_m, north_m, log_height, heading_rad, pitch_rad] = p.sigma.map(|s| s as f32);
    Spread {
        east_m,
        north_m,
        log_height,
        heading_rad,
        pitch_rad,
    }
}

fn height_of(v: &ViewState) -> f64 {
    tuile_core::geo::ecef_to_geodetic(v.position()).height
}

/// The tiles each pose lists in `needs` (bit `k`: `poses[k]`), each with
/// its quantised chance: what the session hands the budget
/// ([`tuile_core::pose::predicted_wants`]).
fn chances(poses: &[(ViewState, Spread, u16)], needs: &AheadNeeds) -> Vec<Vec<(TileId, u16)>> {
    let poses: Vec<PredictedPose> = poses
        .iter()
        .map(|(view, spread, weight)| PredictedPose {
            view: *view,
            spread: *spread,
            weight_permille: *weight,
            due: Micros::ZERO,
        })
        .collect();
    tuile_core::pose::predicted_wants(needs, &poses)
        .into_iter()
        .map(|w| w.into_iter().map(|(t, q, _)| (t, q)).collect())
        .collect()
}

/// The union of the envelopes as one: round the farthest horizon's pose,
/// its field widened to hold the others'.
fn union_of(envelopes: &[Envelope]) -> Option<Envelope> {
    let last = envelopes.last()?;
    let mut widen = 0.0f64;
    for e in envelopes {
        let off = e
            .view
            .direction()
            .dot(last.view.direction())
            .clamp(-1.0, 1.0)
            .acos();
        widen = widen.max(e.widen_rad + off);
    }
    Some(Envelope {
        view: last.view,
        widen_rad: widen,
    })
}

/// How a step's ahead part went: tiles visited past the present
/// frontier, exact tests, the envelopes' checks, tiles listed, chances
/// priced.
#[derive(Clone, Copy, Default)]
struct Work {
    visited: u64,
    tests: u64,
    checks: u64,
    listed: u64,
    priced: u64,
    /// The pass's outcomes: agreed, diverged, culled out, culled band.
    outcomes: [u64; 4],
}

impl Work {
    fn add(&mut self, needs: &AheadNeeds, priced: usize) {
        self.visited += u64::from(needs.visited);
        self.tests += needs.tests;
        self.checks += needs.checks;
        self.listed += needs.tiles.len() as u64;
        self.priced += priced as u64;
        let o = needs.outcomes;
        for (a, b) in
            self.outcomes
                .iter_mut()
                .zip([o.agreed, o.diverged, o.culled_out, o.culled_band])
        {
            *a += u64::from(b);
        }
    }
}

/// How a prediction's tiles meet the tiles selected: weighted recall,
/// coverage, unused, weighted unused.
fn meet(p: &BTreeMap<TileId, f64>, selected: &HashSet<TileId>) -> (f64, f64, f64, f64) {
    meet_with(p, selected, &HashSet::new())
}

/// [`meet`], with the tiles of `held` counted 1 in the recall and the
/// coverage (the prediction's unused shares are its own).
fn meet_with(
    p: &BTreeMap<TileId, f64>,
    selected: &HashSet<TileId>,
    held: &HashSet<TileId>,
) -> (f64, f64, f64, f64) {
    let n = selected.len().max(1) as f64;
    let recall_w: f64 = selected
        .iter()
        .map(|t| {
            if held.contains(t) {
                1.0
            } else {
                p.get(t).copied().unwrap_or(0.0)
            }
        })
        .sum::<f64>()
        / n;
    let coverage = selected
        .iter()
        .filter(|t| held.contains(t) || p.contains_key(t))
        .count() as f64
        / n;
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
        // whole step (predictor, the one pass, the chances) with the union
        // of the envelopes alone and with each of them.
        let (mut present_ms, mut union_ms, mut step_ms) = (Vec::new(), Vec::new(), Vec::new());
        let (mut chances_ms, mut empty_ms) = (Vec::new(), Vec::new());
        let mut present_rounds: [Vec<f64>; ROUNDS] = Default::default();
        let (mut present_visits, mut union_work, mut work) =
            (0u64, Work::default(), Work::default());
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
            // The present pass alone (the reference), the step with each
            // envelope, the step with their union alone: alternated, ROUNDS
            // times, each frame's fastest kept — another run on the machine
            // slows a round, never all of them. What the views ahead draw
            // must be the present pass's.
            let present = [camera.view_state(VIEWPORT)];
            let poses: Vec<(ViewState, Spread, u16)> = predicted
                .iter()
                .map(|p| {
                    (
                        p.camera.view_state(VIEWPORT),
                        spread_of(p),
                        p.weight_permille,
                    )
                })
                .collect();
            let run_present = || {
                let mut out = TraversalOutput::default();
                let started = Instant::now();
                traverse_with(
                    &tree,
                    &Everything,
                    &present,
                    &config,
                    0,
                    &HashSet::new(),
                    &HashSet::new(),
                    &mut NearestContent::default(),
                    &mut out,
                );
                (started.elapsed().as_secs_f64() * 1e3, out)
            };
            // The step: the envelopes, the one pass, then each pose's chance
            // of holding each tile it lists; `union`, their union alone,
            // priced as the farthest horizon's pose.
            // The one pass with no view ahead: what carrying them costs
            // before any is carried.
            let run_empty = || {
                let (mut out, mut needs) = (TraversalOutput::default(), AheadNeeds::default());
                let started = Instant::now();
                traverse_ahead(
                    &tree,
                    &Everything,
                    &present,
                    &[],
                    &[],
                    &config,
                    0,
                    &HashSet::new(),
                    &HashSet::new(),
                    &mut NearestContent::default(),
                    &mut out,
                    &mut needs,
                );
                (started.elapsed().as_secs_f64() * 1e3, out)
            };
            let run_step = |union: bool| {
                let started = Instant::now();
                let mut envelopes: Vec<Envelope> = poses
                    .iter()
                    .map(|(v, spread, _)| tuile_core::pose::envelope(v, spread, height_of(v)))
                    .collect();
                if union {
                    envelopes = union_of(&envelopes).into_iter().collect();
                }
                let (mut out, mut needs) = (TraversalOutput::default(), AheadNeeds::default());
                traverse_ahead(
                    &tree,
                    &Everything,
                    &present,
                    &[],
                    &envelopes,
                    &config,
                    0,
                    &HashSet::new(),
                    &HashSet::new(),
                    &mut NearestContent::default(),
                    &mut out,
                    &mut needs,
                );
                let passed = started.elapsed().as_secs_f64() * 1e3;
                let priced = if union {
                    &poses[poses.len().saturating_sub(1)..]
                } else {
                    &poses[..]
                };
                let wants = chances(priced, &needs);
                let ms = started.elapsed().as_secs_f64() * 1e3 + micros[i] * 1e-3;
                (ms, ms - passed, out, needs, wants)
            };
            let (mut p_ms, mut s_ms, mut u_ms, mut c_ms) =
                (f64::INFINITY, f64::INFINITY, f64::INFINITY, f64::INFINITY);
            let mut e_ms = f64::INFINITY;
            let mut kept = None;
            // Each round runs the four in a turned order, so that none is
            // always first (after the predictor's work) or always last.
            for (round, this_round) in present_rounds.iter_mut().enumerate() {
                let (mut alone, mut step, mut union, mut empty) = (None, None, None, None);
                for slot in 0..4 {
                    match (round + slot) % 4 {
                        0 => {
                            let (ms, out) = run_present();
                            p_ms = p_ms.min(ms);
                            this_round.push(ms);
                            alone = Some(out);
                        }
                        1 => {
                            let (ms, priced_ms, out, needs, wants) = run_step(false);
                            s_ms = s_ms.min(ms);
                            c_ms = c_ms.min(priced_ms);
                            step = Some((out, needs, wants));
                        }
                        2 => {
                            let (ms, _, out, needs, wants) = run_step(true);
                            u_ms = u_ms.min(ms);
                            union = Some((out, needs, wants));
                        }
                        _ => {
                            let (ms, out) = run_empty();
                            e_ms = e_ms.min(ms);
                            empty = Some(out);
                        }
                    }
                }
                let alone = alone.expect("the present pass ran");
                let (out, needs, wants) = step.expect("the step ran");
                let (union_out, union_needs, union_wants) = union.expect("the union ran");
                let empty_out = empty.expect("the empty pass ran");
                assert_eq!(
                    out.selected, alone.selected,
                    "the views ahead changed what is drawn"
                );
                assert_eq!(union_out.selected, alone.selected);
                assert_eq!(empty_out.selected, alone.selected);
                if kept.is_none() {
                    kept = Some((alone, out, needs, wants, union_needs, union_wants));
                }
            }
            let (alone, present_out, needs, wants, union_needs, union_wants) =
                kept.expect("at least one round");
            present_ms.push(p_ms);
            step_ms.push(s_ms);
            union_ms.push(u_ms);
            chances_ms.push(c_ms);
            empty_ms.push(e_ms);
            work.add(&needs, wants.iter().map(Vec::len).sum());
            union_work.add(&union_needs, union_wants.iter().map(Vec::len).sum());
            walked += 1;
            conflated += needs.tests + needs.checks;
            visited += u64::from(present_out.stats.visited) + u64::from(needs.visited);
            present_visits += u64::from(alone.stats.visited);
            let held: HashSet<TileId> = alone.selected.iter().map(|(t, _)| *t).collect();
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
                    let (a, b, _, _) = meet_with(&p, &selected, &held);
                    before.recall_wp = a;
                    before.coverage_p = b;
                } else {
                    let (a, b, _, _) = meet_with(&BTreeMap::new(), &selected, &held);
                    before.recall_wp = a;
                    before.coverage_p = b;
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
                let mut p: BTreeMap<TileId, f64> = BTreeMap::new();
                let mut json_poses = Vec::new();
                for (pp, tiles) in predicted.iter().zip(&wants) {
                    if pp.at != at {
                        continue;
                    }
                    after.poses += 1;
                    let (nis, ll) =
                        gaussian(error(&truth, &pp.pose), floored(pp.sigma, pp.pose.height));
                    after.nis = nis;
                    after.ll = ll;
                    if !needs.truncated {
                        for (t, q) in tiles {
                            // Fused as the budget does: 1 − Π(1 − p).
                            let e = p.entry(*t).or_insert(0.0);
                            *e = 1.0 - (1.0 - *e) * (1.0 - f64::from(*q) / f64::from(CERTAIN));
                        }
                    }
                    json_poses.push(serde_json::json!({
                        "motion": pp.motion,
                        "weight_permille": pp.weight_permille,
                        "lat": pp.pose.lat, "lon": pp.pose.lon, "height": pp.pose.height,
                        "heading": pp.pose.heading, "pitch": pp.pose.pitch,
                        "sigma": pp.sigma, "tiles": tiles.len(), "truncated": needs.truncated,
                    }));
                }
                let (a, b, c2, d) = meet(&p, &selected);
                after.recall_w = a;
                after.coverage = b;
                after.unused = c2;
                after.unused_w = d;
                after.predicted = p.len() as u64;
                let (a, b, _, _) = meet_with(&p, &selected, &held);
                after.recall_wp = a;
                after.coverage_p = b;
                let msg = serde_json::json!({
                    "trajectory": traj.name, "t": t, "horizon_ms": ms,
                    "truth": {"lat": truth.lat, "lon": truth.lon, "height": truth.height,
                              "heading": truth.heading, "pitch": truth.pitch},
                    "selected": selected.len(),
                    "before": {"nis": before.nis, "ll": before.ll, "recall_w": before.recall_w,
                               "coverage": before.coverage, "recall_wp": before.recall_wp,
                               "coverage_p": before.coverage_p, "unused": before.unused},
                    "after": {"nis": after.nis, "ll": after.ll, "recall_w": after.recall_w,
                              "coverage": after.coverage, "recall_wp": after.recall_wp,
                              "coverage_p": after.coverage_p, "unused": after.unused,
                              "unused_w": after.unused_w},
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
            union_ms,
            step_ms,
            chances_ms,
            empty_ms,
            present_rounds,
            present_visits,
            union: union_work,
            work,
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
    /// The whole step, the union of the envelopes alone: the predictor,
    /// the one pass, the chances, ms.
    union_ms: Vec<f64>,
    /// The whole step with each envelope.
    step_ms: Vec<f64>,
    /// Its part pricing the chances.
    chances_ms: Vec<f64>,
    /// The one pass with no view ahead.
    empty_ms: Vec<f64>,
    /// The present pass alone, each round apart: the machine's noise.
    present_rounds: [Vec<f64>; ROUNDS],
    present_visits: u64,
    union: Work,
    work: Work,
}

/// What a step costs, in milliseconds: the present pass alone, and the
/// whole step with the union of the envelopes alone and with each of
/// them; the tiles each visits, the tests and checks per tile, the tiles
/// listed and priced. Printed and written as Parquet.
/// Each frame is timed this many times, alternating the variants in a
/// turned order (each first twice); its fastest run of each is kept.
const ROUNDS: usize = 8;

fn print_costs(path: &Path, costs: &[Cost]) {
    struct Row {
        name: String,
        /// present, union, step: p50 and p99 each.
        q: [[f64; 2]; 3],
        present_visits: u64,
        union: Work,
        work: Work,
        n: u64,
    }
    let row = |name: &str, group: &[&Cost]| {
        let quantiles = |f: &dyn Fn(&Cost) -> &Vec<f64>| {
            let mut v: Vec<f64> = group.iter().flat_map(|c| f(c).iter().copied()).collect();
            [quantile(&mut v, 0.5), quantile(&mut v, 0.99)]
        };
        let sum = |f: &dyn Fn(&Cost) -> Work| {
            group.iter().fold(Work::default(), |mut a, c| {
                let w = f(c);
                a.visited += w.visited;
                a.tests += w.tests;
                a.checks += w.checks;
                a.listed += w.listed;
                a.priced += w.priced;
                for (x, y) in a.outcomes.iter_mut().zip(w.outcomes) {
                    *x += y;
                }
                a
            })
        };
        Row {
            name: name.to_owned(),
            q: [
                quantiles(&|c| &c.present_ms),
                quantiles(&|c| &c.union_ms),
                quantiles(&|c| &c.step_ms),
            ],
            present_visits: group.iter().map(|c| c.present_visits).sum(),
            union: sum(&|c| c.union),
            work: sum(&|c| c.work),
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
    let pct = |a: f64, b: f64| 100.0 * (a / b - 1.0);
    println!();
    println!(
        "| trajectory | present alone ms p50 | p99 | union alone ms p50 | p99 | overhead p50 | p99 | (a)+(b) ms p50 | p99 | overhead p50 | p99 |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|");
    for r in &rows {
        let [p, u, s] = r.q;
        println!(
            "| {} | {:.3} | {:.3} | {:.3} | {:.3} | {:+.1} % | {:+.1} % | {:.3} | {:.3} | {:+.1} % | {:+.1} % |",
            r.name,
            p[0],
            p[1],
            u[0],
            u[1],
            pct(u[0], p[0]),
            pct(u[1], p[1]),
            s[0],
            s[1],
            pct(s[0], p[0]),
            pct(s[1], p[1]),
        );
    }
    println!();
    println!(
        "| trajectory | no view ahead ms p50 | p99 | chances priced ms p50 | p99 | present p50 per round, ms | noise (max/min − 1) |"
    );
    println!("|---|---|---|---|---|---|---|");
    for (name, group) in std::iter::once(("all", costs.iter().collect::<Vec<_>>()))
        .chain(costs.iter().map(|c| (c.name.as_str(), vec![c])))
    {
        let mut c: Vec<f64> = group
            .iter()
            .flat_map(|g| g.chances_ms.iter().copied())
            .collect();
        let (c50, c99) = (quantile(&mut c, 0.5), quantile(&mut c, 0.99));
        let mut e: Vec<f64> = group
            .iter()
            .flat_map(|g| g.empty_ms.iter().copied())
            .collect();
        let (e50, e99) = (quantile(&mut e, 0.5), quantile(&mut e, 0.99));
        let rounds: Vec<f64> = (0..ROUNDS)
            .map(|r| {
                let mut v: Vec<f64> = group
                    .iter()
                    .flat_map(|g| g.present_rounds[r].iter().copied())
                    .collect();
                quantile(&mut v, 0.5)
            })
            .collect();
        let (lo, hi) = rounds
            .iter()
            .fold((f64::INFINITY, 0.0f64), |(l, h), r| (l.min(*r), h.max(*r)));
        let listed: Vec<String> = rounds.iter().map(|r| format!("{r:.3}")).collect();
        println!(
            "| {name} | {e50:.3} | {e99:.3} | {c50:.3} | {c99:.3} | {} | {:+.1} % |",
            listed.join(" / "),
            pct(hi, lo)
        );
    }
    println!();
    println!(
        "| trajectory | present visits / pass | variant | visits past the frontier / pass | exact tests / tile | checks / tile | tiles listed / pass | chances priced / pass | agreed | diverged | culled out | culled band |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|");
    for r in &rows {
        let n = r.n.max(1) as f64;
        for (label, w) in [("union alone", r.union), ("(a)+(b)", r.work)] {
            let tiles = (r.present_visits + w.visited).max(1) as f64;
            let outcomes = w.outcomes.iter().sum::<u64>().max(1) as f64;
            let share = |o: u64| 100.0 * o as f64 / outcomes;
            println!(
                "| {} | {:.0} | {} | {:.0} | {:.3} | {:.3} | {:.0} | {:.0} | {:.1} % | {:.1} % | {:.1} % | {:.1} % |",
                r.name,
                r.present_visits as f64 / n,
                label,
                w.visited as f64 / n,
                w.tests as f64 / tiles,
                w.checks as f64 / tiles,
                w.listed as f64 / n,
                w.priced as f64 / n,
                share(w.outcomes[0]),
                share(w.outcomes[1]),
                share(w.outcomes[2]),
                share(w.outcomes[3]),
            );
        }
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
        ("present_ms_p50", x(&|r| r.q[0][0])),
        ("present_ms_p99", x(&|r| r.q[0][1])),
        ("union_ms_p50", x(&|r| r.q[1][0])),
        ("union_ms_p99", x(&|r| r.q[1][1])),
        ("step_ms_p50", x(&|r| r.q[2][0])),
        ("step_ms_p99", x(&|r| r.q[2][1])),
        ("present_visits", u(&|r| r.present_visits)),
        ("union_visits", u(&|r| r.union.visited)),
        ("union_tests", u(&|r| r.union.tests)),
        ("union_checks", u(&|r| r.union.checks)),
        ("union_listed", u(&|r| r.union.listed)),
        ("union_priced", u(&|r| r.union.priced)),
        ("visits", u(&|r| r.work.visited)),
        ("tests", u(&|r| r.work.tests)),
        ("checks", u(&|r| r.work.checks)),
        ("listed", u(&|r| r.work.listed)),
        ("priced", u(&|r| r.work.priced)),
        ("passes", u(&|r| r.n)),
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
    recall_wp: f64,
    coverage_p: f64,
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
                recall_wp: mean(&|e| e.recall_wp),
                coverage_p: mean(&|e| e.coverage_p),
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
        ("recall_wp", x(&|e| e.recall_wp)),
        ("coverage_p", x(&|e| e.coverage_p)),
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
        ("recall_wp", x(&|r| r.recall_wp)),
        ("coverage_p", x(&|r| r.coverage_p)),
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
        "| trajectory | predictor | τ ms | n | NIS mean | NIS median | log-lik | recall (P-weighted) | coverage | recall with the present's | coverage with the present's | unused | unused (P-weighted) | poses | frame µs p50/p99 | passes/ahead tests+checks | visited |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for r in rows {
        println!(
            "| {} | {} | {} | {} | {:.1} | {:.1} | {:.1} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.1} | {:.1}/{:.1} | {}/{} | {} |",
            r.trajectory,
            r.predictor,
            r.horizon_ms,
            r.n,
            r.nis_mean,
            r.nis_median,
            r.ll_mean,
            r.recall_w,
            r.coverage,
            r.recall_wp,
            r.coverage_p,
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
