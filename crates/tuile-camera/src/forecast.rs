// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The poses the camera is likely to hold at each instant to come: the
//! motion model's predictive distribution, cut into a small set of poses a
//! traversal can select tiles under
//! (`docs/explorations/budget-preload-by-expected-value.md` §7bis).
//!
//! # The distribution, per gesture
//!
//! A hand moves the camera along five gestures: a zoom (the log of the
//! height), a turn (the heading), a tilt (the pitch), a pan along the view
//! and a pan across it (metres over the ground). `τ` seconds out, the
//! displacement of each from the present camera is taken as normal,
//!
//! ```text
//! d ~ N(μ, s²)    μ = the filter's drift (its mean, τ out, minus the present)
//!                 s² = w²·τ + σ²(τ)
//! ```
//!
//! `σ(τ)` the filter's own spread and `w` the width of a gesture a hand can
//! start a second out ([`crate::predict::PredictConfig::fan_zoom_per_sqrt_s`]
//! and its siblings): a still camera can always start a gesture, so a
//! gesture's spread is never zero, and the faster the camera already moves
//! one way the further `μ` lies that way.
//!
//! Each gesture's line is cut in three at `±e`, `e = z·s` with `z` such that
//! a still camera's middle bin holds [`PredictConfig::fan_centre_mass`] of
//! it: the gesture one way (`zoom_in`, `turn_left`, …), none, the other
//! way. A bin stands for its pose by the truncated normal's conditional
//! mean, its spread by the conditional standard deviation, and weighs its
//! mass: so a bin's weight falls with how far it lies from the camera and
//! rises with the speed observed its way, and its pose is where the mass
//! of the bin is — a fast zoom's `zoom_in` pose is the zoom carried on.
//!
//! # The poses of an instant
//!
//! The gestures are independent: the cell of one bin per gesture weighs the
//! product of their masses. The poses sent are the cell where nothing
//! moves off its middle bin (`hold` when the camera is still, `mean` when
//! it moves), the ten cells where one gesture does (the three families —
//! level: `zoom_in`/`zoom_out`; sides: `turn_*`, `pan_left`/`pan_right`;
//! depth: `tilt_*`, `pan_forward`/`pan_back` — all ten, always), and the
//! [`PredictConfig::fan_combos`] heaviest cells where two do (`a+b`). Their
//! weights are renormalised over the cells kept, times the probability
//! that the model still holds `τ` out (`e^(−τ/λ)`), and no single gesture
//! the camera can make weighs less than
//! [`PredictConfig::fan_floor_permille`].
//!
//! # Bounded
//!
//! Nothing here extrapolates without a bound: each gesture's displacement
//! is capped by the fastest the hand goes (the zoom by
//! [`PredictConfig::reach_zoom_out_per_s`], the pans by
//! [`PredictConfig::reach_heights_per_s`], the turn and the tilt by
//! [`PredictConfig::max_turn_rad_per_s`] and
//! [`PredictConfig::max_tilt_rad_per_s`], each times `τ`), the height
//! stays within [`PredictConfig::min_height_m`] and
//! [`PredictConfig::max_height_m`], the pitch between the horizon and the
//! nadir, the latitude within [`PredictConfig::max_lat_deg`] of the
//! equator, and the instants are at most [`MAX_INSTANTS`], the poses at
//! most [`MAX_POSES`]. A gesture a bound forbids (a zoom in at the least
//! height) folds its mass into the middle bin and sends no pose.
//!
//! # Cost and determinism
//!
//! A few dozen `erfc` per instant: microseconds (`cargo bench -p
//! tuile-camera`). Plain f64 arithmetic over the model's state, in a fixed
//! order: the same poses in give the same poses out, bit for bit, on one
//! target; what the server decides from them is recorded with its step.

use std::sync::OnceLock;

use crate::predict::{PredictConfig, EAST, HEADING, LOG_HEIGHT, NORTH, PITCH};

/// The most instants a frame predicts.
pub const MAX_INSTANTS: usize = 16;
/// The most poses a frame sends, all instants together: past it the
/// lightest are dropped.
pub const MAX_POSES: usize = 64;
/// The most two-gesture cells an instant may send.
pub const MAX_COMBOS: usize = 8;

/// The lowest pitch a predicted pose looks at (the horizon), radians below
/// it.
pub const PITCH_MIN: f64 = 0.0;
/// The highest: the nadir.
pub const PITCH_MAX: f64 = std::f64::consts::FRAC_PI_2;

/// Every single-gesture label and the middle cells', in their order; a
/// two-gesture cell is two of [`GESTURES`] joined by `+`.
pub const MOTIONS: [&str; 13] = [
    "hold",
    "mean",
    "path",
    "zoom_in",
    "zoom_out",
    "turn_left",
    "turn_right",
    "tilt_up",
    "tilt_down",
    "pan_back",
    "pan_forward",
    "pan_left",
    "pan_right",
];

/// The five gestures, and their label each way (displacement negative,
/// positive): a zoom in lowers the height, a turn right raises the heading
/// (clockwise), a tilt down raises the pitch (below the horizon).
pub const GESTURES: [[&str; 2]; 5] = [
    ["zoom_in", "zoom_out"],
    ["turn_left", "turn_right"],
    ["tilt_up", "tilt_down"],
    ["pan_back", "pan_forward"],
    ["pan_left", "pan_right"],
];

/// The gestures, by index into [`GESTURES`].
const ZOOM: usize = 0;
const TURN: usize = 1;
const TILT: usize = 2;
const ALONG: usize = 3;
const ACROSS: usize = 4;

/// One pose of the fan, in the motion model's channels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FanPose {
    /// The gesture it stands for ([`MOTIONS`], or `a+b`).
    pub motion: &'static str,
    /// Its displacement along that gesture from the present camera (the
    /// first one's, for two): log-height, radians, or metres.
    pub amplitude: f64,
    /// The channels' values there: ground east and north (m), log-height,
    /// heading (unwrapped), pitch.
    pub state: [f64; 5],
    /// One standard deviation per channel, same order.
    pub sigma: [f64; 5],
    /// Its weight among the instant's poses, in `[0, 1]`: they sum to 1
    /// over the cells kept (before the model's survival and the floor).
    pub weight: f64,
    /// Whether it is a single gesture's pose (a family member, floored).
    pub single: bool,
}

/// The standard normal's density.
fn pdf(x: f64) -> f64 {
    (-0.5 * x * x).exp() / (2.0 * std::f64::consts::PI).sqrt()
}

/// The standard normal's distribution function, the same bits on every
/// target ([`libm`]).
fn cdf(x: f64) -> f64 {
    0.5 * libm::erfc(-x / std::f64::consts::SQRT_2)
}

/// `Φ⁻¹(p)` by bisection: called once a frame, for the bins' edge.
fn inv_cdf(p: f64) -> f64 {
    let (mut lo, mut hi) = (-8.0_f64, 8.0_f64);
    for _ in 0..64 {
        let mid = 0.5 * (lo + hi);
        if cdf(mid) < p {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// One bin of a gesture: its mass, and where and how spread its mass is.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Bin {
    mass: f64,
    mean: f64,
    sd: f64,
    /// The camera can reach it.
    feasible: bool,
}

/// The truncated normal `N(mu, s²)` on `[a, b]` (either may be infinite).
fn truncated(mu: f64, s: f64, a: f64, b: f64) -> Bin {
    if s <= 0.0 || !s.is_finite() {
        let inside = mu >= a && mu <= b;
        return Bin {
            mass: if inside { 1.0 } else { 0.0 },
            mean: mu.clamp(a, b),
            sd: 0.0,
            feasible: true,
        };
    }
    let (al, be) = ((a - mu) / s, (b - mu) / s);
    let mass = (cdf(be) - cdf(al)).max(0.0);
    let (pa, pb) = (
        if al.is_finite() { pdf(al) } else { 0.0 },
        if be.is_finite() { pdf(be) } else { 0.0 },
    );
    if mass < 1e-12 {
        // All the mass is past it: its pose is the edge nearest the mass.
        return Bin {
            mass: 0.0,
            mean: mu.clamp(a, b),
            sd: 0.0,
            feasible: true,
        };
    }
    let (apa, bpb) = (
        if al.is_finite() { al * pa } else { 0.0 },
        if be.is_finite() { be * pb } else { 0.0 },
    );
    let shift = (pa - pb) / mass;
    let var = s * s * (1.0 + (apa - bpb) / mass - shift * shift);
    Bin {
        mass,
        mean: (mu + s * shift).clamp(a, b),
        sd: var.max(0.0).sqrt(),
        feasible: true,
    }
}

/// The least displacement a bound must leave for a gesture to be possible.
const POSSIBLE: f64 = 1e-9;

/// One gesture's three bins `[negative, middle, positive]`, for a
/// displacement `N(mu, s²)` cut at `±e`, the camera able to move it within
/// `[lo, hi]` (`lo ≤ 0 ≤ hi`). A side's edge is at most half its bound, so
/// that a gesture is sent whenever the camera can make it at all; a side the
/// bound forbids (`hi` or `lo` at 0) folds into the middle; a side's pose
/// stops at the bound.
fn gesture(mu: f64, s: f64, e: f64, lo: f64, hi: f64) -> [Bin; 3] {
    let (lo, hi) = (lo.min(0.0), hi.max(0.0));
    let (e_minus, e_plus) = (e.min(-0.5 * lo), e.min(0.5 * hi));
    let mut minus = truncated(mu, s, f64::NEG_INFINITY, -e_minus);
    let mut centre = truncated(mu, s, -e_minus, e_plus);
    let mut plus = truncated(mu, s, e_plus, f64::INFINITY);
    for (side, bound, reachable) in [
        (&mut minus, lo, lo < -POSSIBLE),
        (&mut plus, hi, hi > POSSIBLE),
    ] {
        if reachable {
            side.mean = side.mean.clamp(lo, hi);
            side.sd = side.sd.min((hi - lo) * 0.5);
        } else {
            // Its mass is at the bound, inside the middle bin.
            let m = centre.mass + side.mass;
            if m > 0.0 {
                centre.mean = (centre.mass * centre.mean + side.mass * bound) / m;
            }
            centre.mass = m;
            side.mass = 0.0;
            side.feasible = false;
        }
    }
    centre.mean = centre.mean.clamp(lo, hi);
    [minus, centre, plus]
}

/// The label of the cell `(g1, side1) + (g2, side2)`, sides 0 (negative)
/// or 1, `g1 < g2`: built once, kept for the program's life.
fn combo_label(g1: usize, s1: usize, g2: usize, s2: usize) -> &'static str {
    static LABELS: OnceLock<Vec<&'static str>> = OnceLock::new();
    let table = LABELS.get_or_init(|| {
        let mut out = Vec::with_capacity(100);
        for a in GESTURES.iter().flatten() {
            for b in GESTURES.iter().flatten() {
                out.push(&*Box::leak(format!("{a}+{b}").into_boxed_str()));
            }
        }
        out
    });
    table[((g1 * 2 + s1) * 5 + g2) * 2 + s2]
}

/// The inputs of one instant's fan, in the channels' terms.
pub(crate) struct FanInputs {
    /// The present channels' values.
    pub z: [f64; 5],
    /// The filter's mean and spread `tau` out.
    pub mean: [f64; 5],
    pub sigma: [f64; 5],
    /// The present height, metres (the pans' scale).
    pub height: f64,
    /// The ground direction the present heading looks along: east, north.
    pub forward: [f64; 2],
    pub tau: f64,
    /// The camera moves (the middle cell is `mean`, not `hold`).
    pub moving: bool,
}

/// How far each gesture may go `tau` out, `[lo, hi]` of its displacement.
fn bounds(c: &PredictConfig, z: &[f64; 5], height: f64, tau: f64) -> [(f64, f64); 5] {
    let tau = tau.max(0.0);
    let zoom = c.reach_zoom_out_per_s.max(1.0).ln() * tau;
    let turn = c.max_turn_rad_per_s * tau;
    let tilt = c.max_tilt_rad_per_s * tau;
    let pan = c.reach_heights_per_s * height.max(1.0) * tau;
    let (hmin, hmax) = (c.min_height_m.max(1e-3).ln(), c.max_height_m.max(1.0).ln());
    [
        (
            (-zoom).max(hmin - z[LOG_HEIGHT]),
            zoom.min(hmax - z[LOG_HEIGHT]),
        ),
        (-turn, turn),
        (
            (-tilt).max(PITCH_MIN - z[PITCH]),
            tilt.min(PITCH_MAX - z[PITCH]),
        ),
        (-pan, pan),
        (-pan, pan),
    ]
}

/// The edge of the bins in standard deviations: `Φ⁻¹((1 + c)/2)` for a
/// middle bin of mass `c` when nothing moves.
pub(crate) fn edge_z(centre_mass: f64) -> f64 {
    inv_cdf(0.5 * (1.0 + centre_mass.clamp(0.01, 0.999)))
}

/// The mean pose `tau` out, every gesture's drift capped by its bound:
/// the channels' values.
pub(crate) fn bounded_mean(c: &PredictConfig, f: &FanInputs) -> [f64; 5] {
    let b = bounds(c, &f.z, f.height, f.tau);
    let (fw, r) = (f.forward, [f.forward[1], -f.forward[0]]);
    let (de, dn) = (f.mean[EAST] - f.z[EAST], f.mean[NORTH] - f.z[NORTH]);
    let along = (de * fw[0] + dn * fw[1]).clamp(b[ALONG].0, b[ALONG].1);
    let across = (de * r[0] + dn * r[1]).clamp(b[ACROSS].0, b[ACROSS].1);
    let d = |ch: usize, g: usize| (f.mean[ch] - f.z[ch]).clamp(b[g].0.min(0.0), b[g].1.max(0.0));
    [
        f.z[EAST] + along * fw[0] + across * r[0],
        f.z[NORTH] + along * fw[1] + across * r[1],
        f.z[LOG_HEIGHT] + d(LOG_HEIGHT, ZOOM),
        f.z[HEADING] + d(HEADING, TURN),
        f.z[PITCH] + d(PITCH, TILT),
    ]
}

/// Each gesture's displacement `tau` out, `N(μ, s²)` (see the module), and
/// how far the camera may move it, `[lo, hi]`: `(μ, s, bounds)`, in
/// [`GESTURES`]' order.
fn displacements(c: &PredictConfig, f: &FanInputs) -> ([f64; 5], [f64; 5], [(f64, f64); 5]) {
    let tau = f.tau.max(0.0);
    let b = bounds(c, &f.z, f.height, tau);
    let (fw, r) = (f.forward, [f.forward[1], -f.forward[0]]);
    let (de, dn) = (f.mean[EAST] - f.z[EAST], f.mean[NORTH] - f.z[NORTH]);
    let h = f.height.max(1.0);
    let mu = [
        f.mean[LOG_HEIGHT] - f.z[LOG_HEIGHT],
        f.mean[HEADING] - f.z[HEADING],
        f.mean[PITCH] - f.z[PITCH],
        de * fw[0] + dn * fw[1],
        de * r[0] + dn * r[1],
    ];
    let filter = [
        f.sigma[LOG_HEIGHT],
        f.sigma[HEADING],
        f.sigma[PITCH],
        (f.sigma[EAST] * fw[0]).hypot(f.sigma[NORTH] * fw[1]),
        (f.sigma[EAST] * r[0]).hypot(f.sigma[NORTH] * r[1]),
    ];
    let width = [
        c.fan_zoom_per_sqrt_s,
        c.fan_turn_per_sqrt_s,
        c.fan_tilt_per_sqrt_s,
        c.fan_pan_heights_per_sqrt_s * h,
        c.fan_pan_heights_per_sqrt_s * h,
    ];
    let s = std::array::from_fn(|g| (width[g] * width[g] * tau + filter[g] * filter[g]).sqrt());
    (mu, s, b)
}

/// One instant's envelope: the whole predictive distribution as one pose
/// and its spread — each gesture's displacement `N(μ, s²)` within the
/// camera's bounds, by its mean and its standard deviation, the same
/// normal [`fan`] cuts in bins. Labelled `mean` when the camera moves,
/// `hold` when it is still; its weight 1.
pub(crate) fn envelope(c: &PredictConfig, f: &FanInputs) -> FanPose {
    let (mu, s, b) = displacements(c, f);
    let (fw, r) = (f.forward, [f.forward[1], -f.forward[0]]);
    let g: [Bin; 5] = std::array::from_fn(|g| {
        let (lo, hi) = (b[g].0.min(0.0), b[g].1.max(0.0));
        let mut bin = truncated(mu[g], s[g], lo, hi);
        bin.sd = bin.sd.min((hi - lo) * 0.5);
        bin
    });
    let (al, ac) = (g[ALONG], g[ACROSS]);
    FanPose {
        motion: if f.moving { "mean" } else { "hold" },
        amplitude: 0.0,
        state: [
            f.z[EAST] + al.mean * fw[0] + ac.mean * r[0],
            f.z[NORTH] + al.mean * fw[1] + ac.mean * r[1],
            f.z[LOG_HEIGHT] + g[ZOOM].mean,
            f.z[HEADING] + g[TURN].mean,
            f.z[PITCH] + g[TILT].mean,
        ],
        sigma: [
            (al.sd * fw[0]).hypot(ac.sd * r[0]),
            (al.sd * fw[1]).hypot(ac.sd * r[1]),
            g[ZOOM].sd,
            g[TURN].sd,
            g[TILT].sd,
        ],
        weight: 1.0,
        single: false,
    }
}

/// One instant's fan (see the module), heaviest middle first, then the ten
/// single gestures a bound allows in [`GESTURES`]' order, then the
/// two-gesture cells by weight.
pub(crate) fn fan(c: &PredictConfig, f: &FanInputs, z_edge: f64) -> Vec<FanPose> {
    let (mu, s, b) = displacements(c, f);
    let (fw, r) = (f.forward, [f.forward[1], -f.forward[0]]);
    let bins: [[Bin; 3]; 5] =
        std::array::from_fn(|g| gesture(mu[g], s[g], z_edge * s[g], b[g].0, b[g].1));
    // A cell: one bin per gesture, 0 negative, 1 middle, 2 positive.
    let cell = |pick: [usize; 5], motion: &'static str, amplitude: f64, single: bool| {
        let mut weight = 1.0;
        for g in 0..5 {
            weight *= bins[g][pick[g]].mass;
        }
        let rep = |g: usize| bins[g][pick[g]];
        let (al, ac) = (rep(ALONG), rep(ACROSS));
        FanPose {
            motion,
            amplitude,
            state: [
                f.z[EAST] + al.mean * fw[0] + ac.mean * r[0],
                f.z[NORTH] + al.mean * fw[1] + ac.mean * r[1],
                f.z[LOG_HEIGHT] + rep(ZOOM).mean,
                f.z[HEADING] + rep(TURN).mean,
                f.z[PITCH] + rep(TILT).mean,
            ],
            sigma: [
                (al.sd * fw[0]).hypot(ac.sd * r[0]),
                (al.sd * fw[1]).hypot(ac.sd * r[1]),
                rep(ZOOM).sd,
                rep(TURN).sd,
                rep(TILT).sd,
            ],
            weight,
            single,
        }
    };
    let mut out = Vec::with_capacity(11 + MAX_COMBOS);
    out.push(cell(
        [1; 5],
        if f.moving { "mean" } else { "hold" },
        0.0,
        false,
    ));
    for g in 0..5 {
        for side in [0usize, 2] {
            if !bins[g][side].feasible {
                continue;
            }
            let mut pick = [1; 5];
            pick[g] = side;
            out.push(cell(pick, GESTURES[g][side / 2], bins[g][side].mean, true));
        }
    }
    let combos = c.fan_combos.min(MAX_COMBOS);
    if combos > 0 {
        let mut pairs = Vec::with_capacity(40);
        for g1 in 0..5 {
            for g2 in g1 + 1..5 {
                for s1 in [0usize, 2] {
                    for s2 in [0usize, 2] {
                        if !bins[g1][s1].feasible || !bins[g2][s2].feasible {
                            continue;
                        }
                        let mut pick = [1; 5];
                        pick[g1] = s1;
                        pick[g2] = s2;
                        let label = combo_label(g1, s1 / 2, g2, s2 / 2);
                        pairs.push(cell(pick, label, bins[g1][s1].mean, false));
                    }
                }
            }
        }
        // Heaviest first; ties in the fixed order above (a stable sort).
        pairs.sort_by(|a, b| b.weight.total_cmp(&a.weight));
        out.extend(pairs.into_iter().take(combos).filter(|p| p.weight > 0.0));
    }
    let kept: f64 = out.iter().map(|p| p.weight).sum();
    if kept > 0.0 {
        for p in &mut out {
            p.weight /= kept;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(mu: [f64; 5], tau: f64) -> FanInputs {
        let z = [0.0, 0.0, 10_000f64.ln(), 0.3, 0.8];
        let mut mean = z;
        for i in 0..5 {
            mean[i] += mu[i];
        }
        FanInputs {
            z,
            mean,
            sigma: [0.0; 5],
            height: 10_000.0,
            forward: [0.3f64.sin(), 0.3f64.cos()],
            tau,
            moving: mu.iter().any(|m| *m != 0.0),
        }
    }

    fn weight(f: &[FanPose], label: &str) -> f64 {
        f.iter()
            .find(|p| p.motion == label)
            .map_or(0.0, |p| p.weight)
    }

    /// A still camera: the middle cell is the heaviest, and every one of
    /// the ten single gestures has a weight of its own, the same both ways.
    #[test]
    fn a_still_camera_can_start_every_gesture() {
        let c = PredictConfig::default();
        let f = fan(&c, &inputs([0.0; 5], 0.5), edge_z(c.fan_centre_mass));
        assert_eq!(f[0].motion, "hold");
        for pair in GESTURES {
            let (a, b) = (weight(&f, pair[0]), weight(&f, pair[1]));
            assert!(a > 0.01 && a < f[0].weight, "{pair:?}: {a}");
            assert!((a - b).abs() < 1e-12, "{pair:?}: {a} vs {b}");
        }
        let total: f64 = f.iter().map(|p| p.weight).sum();
        assert!((total - 1.0).abs() < 1e-9, "{total}");
    }

    /// A zoom in under way: `zoom_in` outweighs `zoom_out`, and its pose
    /// lies where the zoom carries the camera.
    #[test]
    fn a_zoom_under_way_weighs_its_own_way() {
        let c = PredictConfig::default();
        let drift = -0.6;
        let f = fan(
            &c,
            &inputs([0.0, 0.0, drift, 0.0, 0.0], 0.5),
            edge_z(c.fan_centre_mass),
        );
        let (zin, zout) = (weight(&f, "zoom_in"), weight(&f, "zoom_out"));
        assert!(zin > 10.0 * zout, "{zin} {zout}");
        let p = f.iter().find(|p| p.motion == "zoom_in").expect("zoom_in");
        assert!(p.amplitude < drift * 0.8, "{}", p.amplitude);
    }

    /// The further a gesture's bin, the lighter: the edge pushed out, the
    /// sides weigh less.
    #[test]
    fn a_wider_middle_makes_the_sides_lighter() {
        let c = PredictConfig::default();
        let i = inputs([0.0; 5], 0.5);
        let near = fan(&c, &i, edge_z(0.5));
        let far = fan(&c, &i, edge_z(0.95));
        assert!(weight(&far, "turn_left") < weight(&near, "turn_left"));
    }

    /// No extrapolation without a bound: a zoom out at a wild rate stops at
    /// the fastest zoom, a pitch at the nadir sends no tilt down, a camera
    /// at the least height no zoom in.
    #[test]
    fn every_gesture_is_bounded() {
        let c = PredictConfig::default();
        let z = edge_z(c.fan_centre_mass);
        let wild = fan(&c, &inputs([0.0, 0.0, 50.0, 0.0, 0.0], 1.0), z);
        let cap = c.reach_zoom_out_per_s.ln();
        for p in &wild {
            assert!(p.state[LOG_HEIGHT] - 10_000f64.ln() <= cap + 1e-9, "{p:?}");
        }
        let mut nadir = inputs([0.0; 5], 1.0);
        nadir.z[PITCH] = PITCH_MAX;
        nadir.mean[PITCH] = PITCH_MAX;
        let f = fan(&c, &nadir, z);
        assert_eq!(weight(&f, "tilt_down"), 0.0);
        assert!(weight(&f, "tilt_up") > 0.0);
        for p in &f {
            assert!(p.state[PITCH] <= PITCH_MAX + 1e-12, "{p:?}");
        }
        let mut low = inputs([0.0; 5], 1.0);
        low.z[LOG_HEIGHT] = c.min_height_m.ln();
        low.mean[LOG_HEIGHT] = low.z[LOG_HEIGHT];
        let f = fan(&c, &low, z);
        assert!(f.iter().all(|p| p.motion != "zoom_in"));
        let total: f64 = f.iter().map(|p| p.weight).sum();
        assert!((total - 1.0).abs() < 1e-9, "the mass folds in: {total}");
    }

    /// Two-gesture cells: at most the configured number, labelled `a+b`.
    #[test]
    fn two_gesture_cells_are_bounded_and_labelled() {
        let c = PredictConfig {
            fan_combos: 3,
            ..PredictConfig::default()
        };
        let f = fan(&c, &inputs([0.0; 5], 0.5), edge_z(c.fan_centre_mass));
        let combos: Vec<_> = f.iter().filter(|p| p.motion.contains('+')).collect();
        assert_eq!(combos.len(), 3);
        assert_eq!(f.len(), 1 + 10 + 3);
        assert_eq!(combo_label(ZOOM, 0, TURN, 1), "zoom_in+turn_right");
    }

    /// The envelope is the distribution the fan cuts: where no bound
    /// binds, its pose is the drift and its spread each gesture's whole
    /// `s`; the cells that move one gesture alone, weighed, have its mean
    /// and (with each bin's own spread) its variance.
    #[test]
    fn the_envelope_is_the_distribution_the_fan_cuts() {
        let c = PredictConfig {
            fan_combos: 0,
            ..PredictConfig::default()
        };
        let i = inputs([0.0, 0.0, -0.05, 0.02, 0.01], 0.5);
        let e = envelope(&c, &i);
        assert_eq!(e.motion, "mean");
        let f = fan(&c, &i, edge_z(c.fan_centre_mass));
        let (mu, s, _) = displacements(&c, &i);
        for (ch, g) in [(LOG_HEIGHT, ZOOM), (HEADING, TURN), (PITCH, TILT)] {
            assert!(
                (e.state[ch] - (i.z[ch] + mu[g])).abs() < 1e-3 * s[g],
                "{ch}"
            );
            assert!((e.sigma[ch] - s[g]).abs() < 1e-3 * s[g], "{ch}");
            let cells: Vec<&FanPose> = f
                .iter()
                .filter(|p| {
                    p.motion == "mean" || p.motion == GESTURES[g][0] || p.motion == GESTURES[g][1]
                })
                .collect();
            let w: f64 = cells.iter().map(|p| p.weight).sum();
            let mean = cells.iter().map(|p| p.weight * p.state[ch]).sum::<f64>() / w;
            let var = cells
                .iter()
                .map(|p| p.weight * (p.sigma[ch].powi(2) + (p.state[ch] - mean).powi(2)))
                .sum::<f64>()
                / w;
            assert!(
                (mean - e.state[ch]).abs() < 1e-3 * s[g],
                "{ch}: {mean} vs {}",
                e.state[ch]
            );
            assert!(
                (var.sqrt() - e.sigma[ch]).abs() < 1e-3 * s[g],
                "{ch}: {} vs {}",
                var.sqrt(),
                e.sigma[ch]
            );
        }
    }

    /// The envelope is bounded as the fan is: a wild zoom out stops at the
    /// fastest zoom, a pitch at the nadir does not go past it.
    #[test]
    fn the_envelope_is_bounded() {
        let c = PredictConfig::default();
        let wild = envelope(&c, &inputs([0.0, 0.0, 50.0, 0.0, 0.0], 1.0));
        let cap = c.reach_zoom_out_per_s.ln();
        assert!(
            wild.state[LOG_HEIGHT] - 10_000f64.ln() <= cap + 1e-9,
            "{wild:?}"
        );
        let mut nadir = inputs([0.0; 5], 1.0);
        nadir.z[PITCH] = PITCH_MAX;
        nadir.mean[PITCH] = PITCH_MAX;
        let e = envelope(&c, &nadir);
        assert!(e.state[PITCH] <= PITCH_MAX + 1e-12, "{e:?}");
        assert!(e.sigma[PITCH] > 0.0, "a tilt up stays possible");
    }

    /// The truncated normal's moments, against known values: the upper half
    /// of a standard normal has mean `√(2/π)` and variance `1 − 2/π`.
    #[test]
    fn the_truncated_moments_are_right() {
        let b = truncated(0.0, 1.0, 0.0, f64::INFINITY);
        assert!((b.mass - 0.5).abs() < 1e-12);
        assert!((b.mean - (2.0 / std::f64::consts::PI).sqrt()).abs() < 1e-12);
        assert!((b.sd - (1.0 - 2.0 / std::f64::consts::PI).sqrt()).abs() < 1e-12);
        assert!((inv_cdf(0.975) - 1.959_964).abs() < 1e-5);
    }
}
