// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What one tile costs: the error pass, a cut at a tolerance, and the
//! control it has to be read against.
//!
//! ```text
//! cargo run --release -p tuile-simplify --example bench
//! ```
//!
//! **The control is the full grid**: the mesh a reader hands over today,
//! built the only way it can be — every sample a vertex, two triangles a
//! cell. A simplification that costs more than handing the grid over has
//! bought nothing, and the figure below says by how much.
//!
//! Timings are of this machine and this build. The load at the time is the
//! other half of the measurement; the run prints neither, so state it.

use std::time::Instant;

use tuile_simplify::{worst_error, Errors, Grid};

/// What a survey is asked for once a grid of 2ᵏ+1 is wanted: 256 steps.
const SIDE: usize = 257;

fn main() {
    // Ground at four scales: a ridge, side valleys, gullies, and a metre of
    // texture. Deliberately **not** noise one sample wide — ground that
    // jumps metres between neighbouring samples cannot be simplified by
    // anything, and a run against it measures only that. (It was measured
    // against exactly that by mistake once, and read as a result.)
    let heights: Vec<f32> = (0..SIDE)
        .flat_map(|y| (0..SIDE).map(move |x| (x as f32, y as f32)))
        .map(|(x, y)| {
            let (u, v) = (x / 60.0, y / 60.0);
            420.0 * u.sin() * v.cos()
                + 60.0 * (2.7 * u).sin() * (2.1 * v).sin()
                + 8.0 * (9.0 * u).sin() * (7.0 * v).cos()
                + (31.0 * u).sin()
        })
        .collect();
    let grid = Grid::new(SIDE, &heights).expect("a grid of 2^k + 1");
    let full = 2 * grid.steps() * grid.steps();

    // The control: the full grid as a mesh, which is what is handed over
    // today. Built the cheapest way there is — straight down the cells.
    let started = Instant::now();
    let mut control = 0usize;
    for y in 0..grid.steps() as u32 {
        for x in 0..grid.steps() as u32 {
            for corner in [(x, y), (x + 1, y), (x + 1, y + 1), (x, y + 1)] {
                control += usize::from(grid.at(corner) != f32::MIN);
            }
        }
    }
    let control_took = started.elapsed();
    assert_eq!(control, 4 * grid.steps() * grid.steps());

    let started = Instant::now();
    let errors = Errors::of(&grid);
    let pass = started.elapsed();

    println!("A tile of {SIDE} points a side, {full} triangles as a grid.");
    println!(
        "heights {:.1} to {:.1} m; the hierarchy's worst is {:.2} m.\n",
        heights.iter().copied().fold(f32::MAX, f32::min),
        heights.iter().copied().fold(f32::MIN, f32::max),
        errors.worst(),
    );
    println!(
        "  the control, walking the grid's cells once : {:>8.2} ms",
        control_took.as_secs_f64() * 1000.0
    );
    println!(
        "  the error pass, once a tile                : {:>8.2} ms  ({:.1}x the control)\n",
        pass.as_secs_f64() * 1000.0,
        pass.as_secs_f64() / control_took.as_secs_f64()
    );
    println!(
        "{:<12} {:>9} {:>12} {:>10} {:>9}",
        "tolerance", "triangles", "of the grid", "worst m", "cut in"
    );
    for tolerance in [0.05f32, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 20.0] {
        let started = Instant::now();
        let tin = errors.mesh(tolerance);
        let cut = started.elapsed();
        println!(
            "{tolerance:<12} {:>9} ({:>7} promised) {:>11.1}x {:>10.3} {:>7.2} ms",
            tin.triangle_count(),
            errors.triangles_at(tolerance),
            full as f64 / tin.triangle_count().max(1) as f64,
            worst_error(&grid, &tin),
            cut.as_secs_f64() * 1000.0,
        );
    }
    println!(
        "\nThe worst column is measured against every one of the {} samples,\n\
         not read off the hierarchy that built the mesh.",
        SIDE * SIDE
    );
}
