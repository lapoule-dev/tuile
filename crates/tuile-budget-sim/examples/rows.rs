// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Diagnostic only (local, never committed): where on the screen the ground
//! reaches its level late. 81 points of the window (3 × 3 in each cell of a
//! 3 × 3 grid) are cast on the ground every step; at each, the finest drawn
//! mesh covering it gives the mesh level and the drape level worn. The
//! target of a point is what it wears once the view has settled (the run's
//! last step). Per row and cell: levels missing over time, the seconds after
//! the motion until the point stays at its target, and the rounds (how many
//! times its mesh level stepped up after the motion).
//!
//! rows <zoom-out|zoom-in|yaw> [--pitch 17] [--seed 101] [--slots 16]
//!      [--net app|sim] [--rest 25]

use tuile_budget::{Decisions, ResourceId};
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

const MOVE_AT: f64 = 13.0;

fn looking_at(cx: f64, cy: f64, h: f64, p: f64, hd: f64) -> Camera {
    let back = h / p.tan();
    Camera {
        x: cx - back * hd.cos(),
        y: cy - back * hd.sin(),
        h,
        heading: hd,
        pitch: p,
    }
}

fn path(kind: &str, t: f64, p: f64, dur: f64, ratio: f64) -> Camera {
    let (cx, cy) = (0.6 * SIDE, 0.5 * SIDE);
    let near = (t / 5.0).min(1.0);
    let ax = cx - 20_000.0 * (1.0 - near);
    let k = ((t - MOVE_AT) / dur).clamp(0.0, 1.0);
    match kind {
        // A dolly about the screen's centre, the viewer's wheel.
        "zoom-out" => looking_at(ax, cy, 2_000.0 * (ratio.log2() * k).exp2(), p, 0.0),
        "zoom-in" => looking_at(
            ax,
            cy,
            2_000.0 * ratio * (-(ratio.log2()) * k).exp2(),
            p,
            0.0,
        ),
        // A turn in place at 3 km: half a turn in `dur` seconds.
        "yaw" => {
            let mut c = looking_at(ax, cy, 3_000.0, p, 0.0);
            c.heading = std::f64::consts::PI * k;
            c
        }
        _ => panic!("zoom-out, zoom-in or yaw"),
    }
}

/// The ground point under screen point `(sx, sy)` (−1…1, up positive), as
/// the simulation's desktop lens sees it (60° across, 1920 × 1080).
fn ground(cam: &Camera, sx: f64, sy: f64) -> Option<(f64, f64)> {
    let (hs, hc) = cam.heading.sin_cos();
    let (ps, pc) = cam.pitch.sin_cos();
    let forward = [pc * hc, pc * hs, -ps];
    let right = [hs, -hc, 0.0];
    let up = [hc * ps, hs * ps, pc];
    let tr = 30f64.to_radians().tan();
    let tu = tr * 1080.0 / 1920.0;
    let d: Vec<f64> = (0..3)
        .map(|i| forward[i] + sx * tr * right[i] + sy * tu * up[i])
        .collect();
    if d[2] >= -1e-6 {
        return None;
    }
    let t = cam.h / -d[2];
    Some((cam.x + t * d[0], cam.y + t * d[1]))
}

fn square(l: u32, x: u64, y: u64) -> [f64; 4] {
    let s = SIDE / f64::from(1u32 << l);
    [
        x as f64 * s,
        (x + 1) as f64 * s,
        y as f64 * s,
        (y + 1) as f64 * s,
    ]
}

/// The finest drawn ground mesh covering `(x, y)`: its level and the finest
/// drape it wears.
fn drawn_at(d: &Decisions, x: f64, y: f64) -> Option<(u32, u32)> {
    let mut best: Option<(u32, u32)> = None;
    for item in &d.draw.items {
        let ResourceId::Mesh(m) = item.mesh else {
            continue;
        };
        if m.tag() != 0 {
            continue;
        }
        let (l, tx, ty) = m.terrain_coord();
        let [x0, x1, y0, y1] = square(l, tx, ty);
        if x < x0 || x >= x1 || y < y0 || y >= y1 {
            continue;
        }
        let drape = item.drapes.iter().map(|c| c.level).max().unwrap_or(0);
        if best.is_none_or(|b| l > b.0) {
            best = Some((l, drape));
        }
    }
    best
}

const N: usize = 9;

fn main() {
    let kind = std::env::args().nth(1).unwrap_or_else(|| "zoom-out".into());
    let p = number("--pitch", 17.0).to_radians();
    let seed = number("--seed", 101.0) as u64;
    let rest = number("--rest", 25.0);
    let dur = number("--dur", if kind == "yaw" { 1.0 } else { 2.0 });
    let ratio = number("--ratio", 30.0);
    let slots = number("--slots", 16.0) as u32;
    let mut profile = Profile::desktop();
    // The app's quota (`BudgetConfig::interactive`: 16 each) at `--slots`.
    profile.budget.max_in_flight = tuile_budget::PerClass([slots, slots, slots, 4, 4]);
    for s in [&mut profile.net.meshes, &mut profile.net.imagery] {
        s.stall_permille = 0;
    }
    if value("--net").as_deref() != Some("sim") {
        // His session's service means: meshes ~0.26 s, drapes ~0.75 s.
        profile.net.meshes.base_ms = 180.0;
        profile.net.meshes.jitter_ms = 80.0;
        profile.net.imagery.base_ms = 550.0;
        profile.net.imagery.jitter_ms = 200.0;
    }
    let mut sim = Sim::new(profile, seed);
    let end = MOVE_AT + dur;
    // The screen points: (row, col, sx, sy).
    let mut points = Vec::new();
    for r in 0..3 {
        for c in 0..3 {
            for i in 0..3 {
                for j in 0..3 {
                    let sx = -1.0 + (2.0 * (3 * c + j) as f64 + 1.0) / N as f64;
                    let sy = 1.0 - (2.0 * (3 * r + i) as f64 + 1.0) / N as f64;
                    points.push((r, c, sx, sy));
                }
            }
        }
    }
    // Per step from the motion's end: per point, (mesh level, drape level).
    let mut times: Vec<f64> = Vec::new();
    let mut trail: Vec<Vec<Option<(u32, u32)>>> = Vec::new();
    loop {
        let t = sim.now.0 as f64 / 1e6;
        if t >= end + rest {
            break;
        }
        let cam = path(&kind, t, p, dur, ratio);
        let (_need, d) = sim.step(cam);
        if t >= end {
            times.push(t - end);
            trail.push(
                points
                    .iter()
                    .map(|&(_, _, sx, sy)| {
                        ground(&cam, sx, sy).and_then(|(x, y)| drawn_at(&d, x, y))
                    })
                    .collect(),
            );
        }
    }
    let last = trail.last().cloned().unwrap_or_default();
    println!(
        "{kind} pitch {:.0}° seed {seed} slots {slots} ratio {ratio} motion {MOVE_AT}-{end} s",
        p.to_degrees()
    );
    // Per point: settle (s), rounds (mesh steps up), levels missing at the
    // motion's end (mesh, drape), target levels.
    let mut by_cell = [[(0.0f64, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32); 3]; 3];
    for (k, &(r, c, _, _)) in points.iter().enumerate() {
        let Some((tm, td)) = last[k] else { continue };
        let mut settle = 0.0f64;
        let mut rounds = 0u32;
        let mut prev: Option<u32> = None;
        for (s, row) in trail.iter().enumerate() {
            let now = row[k];
            let under = now.is_none_or(|(m, dl)| m < tm || dl < td);
            if under {
                settle = times[s];
            }
            if let (Some(a), Some((m, _))) = (prev, now) {
                if m > a {
                    rounds += m - a;
                }
            }
            prev = now.map(|(m, _)| m).or(prev);
        }
        let (m0, d0) = trail.first().and_then(|r| r[k]).unwrap_or((0, 0));
        let e = &mut by_cell[r][c];
        e.0 = e.0.max(settle);
        e.1 += rounds;
        e.2 += tm.saturating_sub(m0);
        e.3 += td.saturating_sub(d0);
        e.4 += 1;
        e.5 = e.5.max(tm);
        e.6 = e.6.max(td);
    }
    println!("cell: settle (s, worst point) | mesh levels missing at motion end (mean) | drape levels missing (mean) | mesh steps up after (mean) | target mesh/drape level (max) | points");
    for (r, row) in by_cell.iter().enumerate() {
        let name = ["top", "middle", "bottom"][r];
        let cells: Vec<String> = row
            .iter()
            .map(|e| {
                let n = f64::from(e.4.max(1));
                format!(
                    "{:5.2} s m{:4.1} d{:4.1} up{:4.1} L{}/{} ({})",
                    e.0,
                    f64::from(e.2) / n,
                    f64::from(e.3) / n,
                    f64::from(e.1) / n,
                    e.5,
                    e.6,
                    e.4
                )
            })
            .collect();
        println!("  {name:6}: {}", cells.join(" | "));
    }
    // Per row, the mean levels missing over time after the motion.
    let mut line = String::from(
        "levels missing (mesh+drape) by row, mean per point, at +0/+1/+2/+4/+8/+12/+16 s:",
    );
    for (r, name) in ["top", "middle", "bottom"].iter().enumerate() {
        let mut parts = Vec::new();
        for at in [0.0, 1.0, 2.0, 4.0, 8.0, 12.0, 16.0] {
            let s = times
                .iter()
                .position(|t| *t >= at)
                .unwrap_or(times.len() - 1);
            let (mut sum, mut n) = (0u32, 0u32);
            for (k, &(pr, _, _, _)) in points.iter().enumerate() {
                if pr != r {
                    continue;
                }
                let Some((tm, td)) = last[k] else { continue };
                let (m, dl) = trail[s][k].unwrap_or((0, 0));
                sum += tm.saturating_sub(m) + td.saturating_sub(dl);
                n += 1;
            }
            parts.push(format!("{:.1}", f64::from(sum) / f64::from(n.max(1))));
        }
        line.push_str(&format!("  {name} [{}]", parts.join(" ")));
    }
    println!("{line}");
    println!(
        "network: {} starts, {} MiB",
        sim.net.network_starts,
        sim.net.network_bytes >> 20
    );
}
