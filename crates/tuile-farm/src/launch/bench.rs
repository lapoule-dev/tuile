// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Launching a flight-bench run (`docs/23-flight-bench.md` §2, lot L10).
//!
//! A run is an execution of the bench job, and everything it needs is in the
//! execution's environment: which scenario, which corridor, which relief,
//! which repetition. The scenario and the corridor are already in the bench
//! store — they are frozen, and a run reads nothing else — so the launcher
//! uploads nothing and assembles nothing. It starts the execution, follows
//! it, and says where the session landed.

use crate::launch::{CommonArgs, Farm, Launch, LaunchError, Result};

/// The flight bench's flags.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct BenchArgs {
    /// The scenario in the bench store: `<name>/<digest>`.
    #[arg(long)]
    pub scenario: String,
    /// The corridor in the bench store: `<name>/<digest>`.
    #[arg(long)]
    pub corridor: String,
    /// The relief the run flies, as the key states it: `ground`, `lidar-hd`,
    /// `3d-tiles`.
    #[arg(long)]
    pub variant: String,
    /// Which repetition of the scenario this is (§6: three a version).
    #[arg(long, default_value_t = 1)]
    pub repetition: u32,
    /// The shaping's seed, in place of the scenario's profile.
    #[arg(long)]
    pub seed: Option<u64>,
    /// Stop the run after this many steps: a shorter, cheaper run.
    #[arg(long)]
    pub max_steps: Option<u64>,
}

/// The bench job, by its definition's name.
pub fn bench_job() -> String {
    std::env::var("TUILE_BENCH_JOB").unwrap_or_else(|_| "tuile-bench-oneoff".to_string())
}

/// The execution: one task, the run's environment, and the `--env K=V` pairs
/// the launcher was given on top (the job's definition is not changed).
///
/// The engine's version and commit are NOT here: they are the image's, baked
/// into it by its build, because a run is keyed by the engine that drew it
/// and a launcher must not be able to claim another.
pub fn bench_launch(job: &str, args: &BenchArgs, common: &CommonArgs) -> Result<Launch> {
    if args.variant.is_empty()
        || !args
            .variant
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(LaunchError::Refused(format!(
            "--variant is lower-case letters, digits and -, not {:?}",
            args.variant
        )));
    }
    for (flag, value) in [
        ("--scenario", &args.scenario),
        ("--corridor", &args.corridor),
    ] {
        if value.split('/').count() != 2 {
            return Err(LaunchError::Refused(format!(
                "{flag} is <name>/<digest>, not {value:?}"
            )));
        }
    }
    let mut env = vec![
        ("BENCH_SCENARIO".to_string(), args.scenario.clone()),
        ("BENCH_CORRIDOR".to_string(), args.corridor.clone()),
        ("BENCH_VARIANT".to_string(), args.variant.clone()),
        ("BENCH_REPETITION".to_string(), args.repetition.to_string()),
    ];
    if let Some(seed) = args.seed {
        env.push(("BENCH_SEED".to_string(), seed.to_string()));
    }
    if let Some(steps) = args.max_steps {
        env.push(("BENCH_MAX_STEPS".to_string(), steps.to_string()));
    }
    env.extend(common.extra_env()?);
    Ok(Launch {
        job: job.to_string(),
        env,
        tasks: 1,
    })
}

/// One run: start it, follow it, and say what it flew.
///
/// Nothing is fetched home. A run is its `session.mcap` in the store, read by
/// the comparison page and by the notebooks; the launcher prints the prefix
/// it was stored under, and the job's last line is the key itself.
pub async fn bench(farm: &Farm, args: &BenchArgs, common: &CommonArgs) -> Result<()> {
    let job = bench_job();
    let launch = bench_launch(&job, args, common)?;
    println!(
        "bench:   {job}, {} over {} ({}), repetition {}",
        args.scenario, args.corridor, args.variant, args.repetition
    );
    farm.launch_and_follow(&launch, common, None).await?;
    if !common.dry_run && !common.no_watch {
        println!(
            "stored:  runs/viewer/{}/{}/…/session.mcap",
            args.variant, args.scenario
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> BenchArgs {
        BenchArgs {
            scenario: "pyrenees-low-ground/0123456789abcdef".into(),
            corridor: "pyrenees-ground/fedcba9876543210".into(),
            variant: "ground".into(),
            repetition: 2,
            seed: None,
            max_steps: None,
        }
    }

    #[test]
    fn an_execution_carries_what_it_flies_and_nothing_of_the_engine() {
        let launch = bench_launch("tuile-bench-oneoff", &args(), &CommonArgs::default())
            .expect("the flags above are well formed");
        assert_eq!(launch.tasks, 1);
        let env: std::collections::HashMap<_, _> = launch.env.into_iter().collect();
        assert_eq!(
            env.get("BENCH_SCENARIO").map(String::as_str),
            Some("pyrenees-low-ground/0123456789abcdef")
        );
        assert_eq!(env.get("BENCH_VARIANT").map(String::as_str), Some("ground"));
        assert_eq!(env.get("BENCH_REPETITION").map(String::as_str), Some("2"));
        // The engine is the image's, never a launcher's claim.
        assert!(!env.contains_key("BENCH_ENGINE_VERSION"));
        assert!(!env.contains_key("BENCH_COMMIT"));
    }

    #[test]
    fn a_scenario_without_its_digest_is_refused() {
        let mut args = args();
        args.scenario = "pyrenees-low-ground".into();
        assert!(bench_launch("j", &args, &CommonArgs::default()).is_err());
    }

    #[test]
    fn a_relief_that_is_not_a_key_name_is_refused() {
        let mut args = args();
        args.variant = "LiDAR HD".into();
        assert!(bench_launch("j", &args, &CommonArgs::default()).is_err());
    }
}
