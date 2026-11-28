// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The score's before/after (`docs/explorations/budget-preload-by-expected-value.md`
//! §7bis.9): every scenario of the catalogue, on each device, on the fast
//! network, with the camera's motion model predicting (an interactive hand),
//! one line per run. A measure, not a gate: run by hand in release, the
//! table pasted into the pull request.
//!
//! ```text
//! cargo test --release -p tuile-budget-sim --test score_measure -- --ignored --nocapture
//! ```

use tuile_budget::Specification;
use tuile_budget_sim::catalogue::scenarios;
use tuile_budget_sim::{run_ahead, Ahead, Device, Network};
use tuile_camera::predict::PredictConfig;

#[test]
#[ignore = "a measure: run by hand in release"]
fn the_scores_before_and_after() {
    println!(
        "| scenario | device | J | holes | deficit l·s | under t·s | starts | wasted | starts beyond present | beyond-present entries/step | drawn/step | drawn off view/step | preempted at rest | decide p50/p99/max µs |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for s in scenarios() {
        for device in Device::ALL {
            let o = run_ahead(
                &s,
                device,
                Network::Fast,
                &Specification::interactive(),
                101,
                1,
                &Ahead::Model(PredictConfig::default()),
            );
            let m = &o.measures;
            let steps = o.steps.max(1) as f64;
            println!(
                "| {} | {} | {:.1} | {} | {:.1} | {} | {} | {} | {} | {:.0} | {:.0} | {:.1} | {} | {:.0}/{:.0}/{:.0} |{}",
                o.scenario,
                o.device,
                o.j,
                o.hole_tile_steps,
                o.deficit_level_seconds,
                o.under_tile_steps,
                o.phases.iter().map(|p| p.starts).sum::<u64>(),
                o.phases.iter().map(|p| p.wasted_starts).sum::<u64>(),
                m.starts_beyond_present,
                m.beyond_present_entry_steps as f64 / steps,
                m.drawn_tile_steps as f64 / steps,
                m.drawn_off_view_tile_steps as f64 / steps,
                m.preempted_at_rest,
                m.decide_us[0],
                m.decide_us[1],
                m.decide_us[2],
                o.broke
                    .as_deref()
                    .map(|b| format!(" BROKE: {b}"))
                    .unwrap_or_default(),
            );
        }
    }
}
