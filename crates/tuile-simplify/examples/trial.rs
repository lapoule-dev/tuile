// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The real survey tiles of the test view, simplified: what it buys and
//! what it costs. **Offline — nothing is rendered and nothing is wired into
//! the engine.**
//!
//! ```text
//! cargo run --release -p tuile-simplify --example trial -- <dir of .bil>
//! ```
//!
//! Each file is `<level>.bil`: a box of 257 by 257 float32 heights, read
//! from the service the built-in catalogue names for the French LiDAR HD
//! relevé, over lon 2.5333 lat 42.6490 — the surveyed ridge the flight
//! `survey-close` measures.
//!
//! **The tolerance is read against the tile's own geometric error**, which
//! is the quantity the quadtree picked the tile by: a quarter of the
//! spacing between its samples. A tile drawn at the distance its level was
//! chosen for tolerates about that; one drawn further away, or standing in
//! for descendants that have not landed, tolerates more, and the multiple
//! is the knob.

use std::time::Instant;

use tuile_simplify::{worst_error, Errors, Grid};

const SIDE: usize = 257;
/// The tile's side in metres at the equator, two root tiles across.
fn tile_side_m(level: u32) -> f64 {
    6_378_137.0 * std::f64::consts::TAU * 0.25 / f64::from(1u32 << level)
}

fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("give the directory holding <level>.bil");
        std::process::exit(2)
    });
    println!(
        "The LiDAR HD relevé over the test view, {SIDE} samples a side, \
         {} triangles a tile as a grid.\n",
        2 * (SIDE - 1) * (SIDE - 1)
    );
    println!(
        "{:<6} {:>8} {:>9} {:>7} {:>9} | {:>9} {:>8} {:>8} | {:>9} {:>8} {:>8}",
        "level",
        "spacing",
        "its error",
        "x err",
        "tolerance",
        "measured",
        "fewer",
        "worst m",
        "bounded",
        "fewer",
        "worst m"
    );
    let mut pass_total = 0.0;
    let mut tiles = 0u32;
    for level in 12..=20u32 {
        let path = format!("{dir}/{level}.bil");
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.len() != SIDE * SIDE * 4 {
            println!("{level:<6} {} bytes, not a {SIDE}² box", bytes.len());
            continue;
        }
        let flat: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        // BIL runs from the north; the grid counts from the south.
        let heights: Vec<f32> = flat
            .as_chunks::<SIDE>()
            .0
            .iter()
            .rev()
            .flatten()
            .copied()
            .collect();
        let grid = match Grid::new(SIDE, &heights) {
            Ok(grid) => grid,
            Err(why) => {
                println!("{level:<6} refused: {why:?}");
                continue;
            }
        };
        let spacing = tile_side_m(level) / (SIDE - 1) as f64;
        let own = 0.25 * spacing;
        let started = Instant::now();
        let errors = Errors::of(&grid);
        let pass = started.elapsed().as_secs_f64() * 1000.0;
        let started = Instant::now();
        let quick = Errors::bounded(&grid);
        let quick_pass = started.elapsed().as_secs_f64() * 1000.0;
        pass_total += pass;
        tiles += 1;
        let full = 2 * (SIDE - 1) * (SIDE - 1);
        for multiple in [1.0f64, 2.0, 4.0, 8.0] {
            let tolerance = (own * multiple) as f32;
            let tin = errors.mesh(tolerance);
            let bounded = quick.mesh(tolerance);
            println!(
                "{:<6} {:>7.2}m {:>8.3}m {:>7.0} {:>8.3}m {:>10} {:>8.1}x {:>8.3} {:>10} {:>8.1}x {:>8.3}",
                if multiple == 1.0 {
                    level.to_string()
                } else {
                    String::new()
                },
                spacing,
                own,
                multiple,
                tolerance,
                tin.triangle_count(),
                full as f64 / tin.triangle_count().max(1) as f64,
                worst_error(&grid, &tin),
                bounded.triangle_count(),
                full as f64 / bounded.triangle_count().max(1) as f64,
                worst_error(&grid, &bounded),
            );
        }
        println!("       the error pass: measured {pass:.2} ms, bounded {quick_pass:.2} ms");
    }
    if tiles > 0 {
        println!(
            "\nthe error pass, mean over {tiles} tiles: {:.2} ms",
            pass_total / f64::from(tiles)
        );
    }
}
