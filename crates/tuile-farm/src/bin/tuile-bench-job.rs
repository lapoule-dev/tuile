// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's job side: one run of a scenario over a corridor, in a
//! container with a card (`docs/23-flight-bench.md` §2, lots L10 and L11).
//!
//! The runner (`tuile-bench-run`) reads directories and writes into a store
//! directory; a job has a bucket. This is the three steps between the two,
//! and nothing else:
//!
//! 1. the scenario (`scenarios/<name>/<digest>/`) and the corridor
//!    (`corridors/<name>/<digest>/`) are brought down from the store into
//!    the task's own working directory;
//! 2. `tuile-bench-run run` flies it, checks it and leaves one complete
//!    `session.mcap` under `<work>/store/runs/…`;
//! 3. that one object goes up to the store, under the key of §3.2, which
//!    states the half (`viewer` or `film`) and the relief the run flew
//!    before the scenario the runner keys it by.
//!
//! It stages and uploads; it decides nothing about the run. Everything the
//! runner needs comes from the environment, because a Cloud Run execution is
//! started with an environment and no arguments:
//!
//! ```text
//! TUILE_STORE_BUCKET   the bench store (gs://…, or an S3 endpoint and its keys)
//! BENCH_HALF           viewer (the film half goes through the film job)
//! BENCH_VARIANT        the relief flown: ground, lidar-hd, 3d-tiles
//! BENCH_SCENARIO       <name>/<digest>
//! BENCH_CORRIDOR       <name>/<digest>
//! BENCH_ENGINE_VERSION v<version>-<12 hex>, baked into the image
//! BENCH_COMMIT         the image's commit, 40 hex, baked into the image
//! BENCH_READBACK_BYTES_MAX  the machine's bound on the readback buffer (§4)
//! BENCH_REPETITION     which repetition this is (1)
//! BENCH_ENCODER        auto | software | hardware (auto)
//! BENCH_SEED, BENCH_MAX_STEPS, BENCH_MEMORY_BYTES, BENCH_MAX_STAGED_BYTES
//! BENCH_WORK           the task's working directory (/work)
//! ```
//!
//! No credential of the sources is read here and none is needed: the corridor
//! was frozen at bake time and is served by the run's own process.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tuile_farm::{ObjectRunStore, RunStore};

/// One run, as the execution's environment states it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    half: String,
    variant: String,
    scenario: String,
    corridor: String,
    engine_version: String,
    commit: String,
    readback_bytes_max: u64,
    repetition: u32,
    encoder: String,
    seed: Option<u64>,
    max_steps: Option<u64>,
    memory_bytes: Option<u64>,
    max_staged_bytes: Option<u64>,
    work: PathBuf,
}

/// The halves a run belongs to. They measure different things and their
/// figures are never compared across (§1, §6): the interactive half runs on
/// the wall clock and waits for nothing, the film half waits for every tile.
const HALVES: [&str; 2] = ["viewer", "film"];

/// A name of the store's keys: lower-case ASCII, digits and `-` (§3.2).
fn is_key_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `<name>/<digest>`, as a scenario and a corridor are addressed (§3.2).
fn is_name_and_digest(s: &str) -> bool {
    match s.split('/').collect::<Vec<_>>()[..] {
        [name, digest] => {
            is_key_name(name)
                && digest.len() == 16
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }
        _ => false,
    }
}

impl Settings {
    /// Read from the environment, each variable through `var`.
    fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let set = |name: &str| {
            var(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let need = |name: &str| set(name).ok_or_else(|| format!("{name} is not set"));
        let number = |name: &str| -> Result<Option<u64>, String> {
            set(name)
                .map(|v| {
                    v.parse::<u64>()
                        .map_err(|_| format!("{name} is not a number: {v}"))
                })
                .transpose()
        };
        let half = need("BENCH_HALF")?;
        if !HALVES.contains(&half.as_str()) {
            return Err(format!("BENCH_HALF is viewer or film, not {half}"));
        }
        let variant = need("BENCH_VARIANT")?;
        if !is_key_name(&variant) {
            return Err(format!(
                "BENCH_VARIANT is lower-case letters, digits and -, not {variant}"
            ));
        }
        let scenario = need("BENCH_SCENARIO")?;
        let corridor = need("BENCH_CORRIDOR")?;
        for (name, value) in [("BENCH_SCENARIO", &scenario), ("BENCH_CORRIDOR", &corridor)] {
            if !is_name_and_digest(value) {
                return Err(format!("{name} is <name>/<16 hex digits>, not {value}"));
            }
        }
        let encoder = set("BENCH_ENCODER").unwrap_or_else(|| "auto".into());
        if !["auto", "software", "hardware"].contains(&encoder.as_str()) {
            return Err(format!(
                "BENCH_ENCODER is auto, software or hardware, not {encoder}"
            ));
        }
        Ok(Settings {
            half,
            variant,
            scenario,
            corridor,
            engine_version: need("BENCH_ENGINE_VERSION")?,
            commit: need("BENCH_COMMIT")?,
            readback_bytes_max: number("BENCH_READBACK_BYTES_MAX")?
                .ok_or("BENCH_READBACK_BYTES_MAX is not set: the machine's bound, no default")?,
            repetition: u32::try_from(number("BENCH_REPETITION")?.unwrap_or(1))
                .map_err(|_| "BENCH_REPETITION is too large".to_string())?,
            encoder,
            seed: number("BENCH_SEED")?,
            max_steps: number("BENCH_MAX_STEPS")?,
            memory_bytes: number("BENCH_MEMORY_BYTES")?,
            max_staged_bytes: number("BENCH_MAX_STAGED_BYTES")?,
            work: PathBuf::from(set("BENCH_WORK").unwrap_or_else(|| "/work".into())),
        })
    }

    /// The runner's arguments for this run.
    fn runner_args(&self, scenario_dir: &Path, corridor_dir: &Path, store: &Path) -> Vec<String> {
        let mut args = vec![
            "run".to_string(),
            scenario_dir.display().to_string(),
            corridor_dir.display().to_string(),
            store.display().to_string(),
            "--engine-version".into(),
            self.engine_version.clone(),
            "--commit".into(),
            self.commit.clone(),
            "--readback-bytes-max".into(),
            self.readback_bytes_max.to_string(),
            "--repetition".into(),
            self.repetition.to_string(),
            "--encoder".into(),
            self.encoder.clone(),
            "--work".into(),
            self.work.join("run").display().to_string(),
        ];
        for (flag, value) in [
            ("--seed", self.seed),
            ("--max-steps", self.max_steps),
            ("--memory-bytes", self.memory_bytes),
            ("--max-staged-bytes", self.max_staged_bytes),
        ] {
            if let Some(v) = value {
                args.push(flag.into());
                args.push(v.to_string());
            }
        }
        args
    }
}

/// The key a finished session is stored under (§3.2), from the key the runner
/// wrote it by: the half and the relief come first, so that a lister walks
/// halves, then reliefs, then scenarios, and never compares across a half.
/// The runner names the run — `runs/<scenario>/<digest>/<version>/<run-id>`
/// — and its session is `session.mcap` under it; it prints the run, not the
/// file. Both are accepted here, because one line of its output is what this
/// reads.
fn stored_key(half: &str, variant: &str, runner_key: &str) -> Result<String, String> {
    let rest = runner_key
        .strip_prefix("runs/")
        .ok_or_else(|| format!("the runner's key does not start with runs/: {runner_key}"))?;
    let run = rest.strip_suffix("/session.mcap").unwrap_or(rest);
    if run.is_empty() || run.ends_with('/') || run.split('/').count() < 4 {
        return Err(format!(
            "the runner's key is not a run: {runner_key} \
             (runs/<scenario>/<digest>/<engine-version>/<run-id>)"
        ));
    }
    Ok(format!("runs/{half}/{variant}/{run}/session.mcap"))
}

/// The session the runner wrote, under the store it was given, from the same
/// one line.
fn session_path(store: &Path, runner_key: &str) -> PathBuf {
    match runner_key.strip_suffix("/session.mcap") {
        Some(_) => store.join(runner_key),
        None => store.join(runner_key).join("session.mcap"),
    }
}

/// Brings `<kind>/<spec>/` down from the store into `<work>/<kind>/<spec>/`,
/// and answers with that directory. Every object of the directory comes, and
/// nothing else: a corridor is its `corridor.toml` and its archives, a
/// scenario its file and its tape.
async fn stage(
    store: &ObjectRunStore,
    work: &Path,
    kind: &str,
    spec: &str,
) -> Result<PathBuf, String> {
    let prefix = format!("{kind}/{spec}");
    let dir = work.join(&prefix);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let entries = store.list(&prefix).await.map_err(|e| e.to_string())?;
    if entries.is_empty() {
        return Err(format!("{prefix} holds nothing in the store"));
    }
    for entry in &entries {
        // A corridor and a scenario are flat directories (§3.2): a key below
        // one is not staged as if it belonged beside its siblings.
        let name = entry
            .key
            .strip_prefix(&format!("{prefix}/"))
            .filter(|name| !name.is_empty() && !name.contains('/'))
            .ok_or_else(|| format!("{} is not a file of {prefix}", entry.key))?;
        let bytes = store
            .get(&entry.key, &dir.join(name))
            .await
            .map_err(|e| format!("{}: {e}", entry.key))?;
        eprintln!("staged {} ({bytes} bytes)", entry.key);
    }
    Ok(dir)
}

/// Runs the runner and answers with the key it printed.
fn fly(
    settings: &Settings,
    scenario: &Path,
    corridor: &Path,
    store: &Path,
) -> Result<String, String> {
    let runner = std::env::var("BENCH_RUNNER").unwrap_or_else(|_| "tuile-bench-run".into());
    let args = settings.runner_args(scenario, corridor, store);
    eprintln!("run {runner} {}", args.join(" "));
    let out = Command::new(&runner)
        .args(&args)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("{runner}: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    print!("{text}");
    if !out.status.success() {
        return Err(format!("{runner} {}", out.status));
    }
    text.lines()
        .next()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("{runner} printed no key"))
}

async fn bench() -> Result<String, String> {
    let settings = Settings::from_vars(|name| std::env::var(name).ok())?;
    let store = ObjectRunStore::from_env().map_err(|e| e.to_string())?;
    let work = settings.work.clone();
    let scenario = stage(&store, &work, "scenarios", &settings.scenario).await?;
    let corridor = stage(&store, &work, "corridors", &settings.corridor).await?;
    let local_store = work.join("store");
    let key = fly(&settings, &scenario, &corridor, &local_store)?;
    let session = session_path(&local_store, &key);
    let stored = stored_key(&settings.half, &settings.variant, &key)?;
    let bytes = store
        .put(&session, &stored)
        .await
        .map_err(|e| format!("{stored}: {e}"))?;
    eprintln!("stored {stored} ({bytes} bytes)");
    Ok(stored)
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    tuile_farm::log_to_stderr();
    match bench().await {
        Ok(key) => {
            println!("{key}");
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("tuile-bench-job: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn vars() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("BENCH_HALF", "viewer"),
            ("BENCH_VARIANT", "ground"),
            ("BENCH_SCENARIO", "pyrenees-low-ground/0123456789abcdef"),
            ("BENCH_CORRIDOR", "pyrenees-ground/fedcba9876543210"),
            ("BENCH_ENGINE_VERSION", "v0.22.0-3615d44c0a1b"),
            ("BENCH_COMMIT", "3615d44c0a1b00000000000000000000000000ab"),
            ("BENCH_READBACK_BYTES_MAX", "268435456"),
        ])
    }

    fn settings_from(vars: &HashMap<&'static str, &'static str>) -> Result<Settings, String> {
        Settings::from_vars(|name| vars.get(name).map(|v| (*v).to_string()))
    }

    #[test]
    fn the_key_states_the_half_and_the_relief_before_the_scenario() {
        assert_eq!(
            stored_key(
                "viewer",
                "ground",
                "runs/pyrenees-low-ground/0123456789abcdef/v0.22.0-3615d44c0a1b/20270101T120000Z-r1-a1b2c3/session.mcap"
            ),
            Ok("runs/viewer/ground/pyrenees-low-ground/0123456789abcdef/v0.22.0-3615d44c0a1b/20270101T120000Z-r1-a1b2c3/session.mcap".to_string())
        );
    }

    #[test]
    fn the_run_the_runner_prints_is_where_its_session_is_read_and_stored() {
        // The runner prints the run, not the file under it: that one line is
        // what names both (the bench's first run on a job was thrown away
        // here, for wanting the file's name).
        let run = "runs/pyrenees-low-ground/4b956cc2a761cc12/v0.22.0-7a331841fb41/20270101T141621Z-r1-502bf7";
        assert_eq!(
            stored_key("viewer", "ground", run),
            Ok(format!(
                "runs/viewer/ground/{}/session.mcap",
                &run["runs/".len()..]
            ))
        );
        assert_eq!(
            session_path(Path::new("/work/store"), run),
            PathBuf::from(format!("/work/store/{run}/session.mcap"))
        );
        assert_eq!(
            session_path(Path::new("/work/store"), &format!("{run}/session.mcap")),
            PathBuf::from(format!("/work/store/{run}/session.mcap"))
        );
    }

    #[test]
    fn a_key_that_is_not_a_run_is_refused() {
        assert!(stored_key("viewer", "ground", "runs/a/b/c").is_err());
        assert!(stored_key("viewer", "ground", "work/session.mcap").is_err());
    }

    #[test]
    fn an_execution_states_its_half_its_relief_and_what_it_flies() {
        let settings = settings_from(&vars()).expect("the environment above is complete");
        assert_eq!(settings.half, "viewer");
        assert_eq!(settings.variant, "ground");
        assert_eq!(settings.repetition, 1);
        assert_eq!(settings.encoder, "auto");
        assert_eq!(settings.work, PathBuf::from("/work"));
    }

    #[test]
    fn a_half_the_bench_does_not_have_is_refused() {
        let mut vars = vars();
        vars.insert("BENCH_HALF", "preview");
        assert!(settings_from(&vars).is_err());
    }

    #[test]
    fn a_scenario_without_its_digest_is_refused() {
        let mut vars = vars();
        vars.insert("BENCH_SCENARIO", "pyrenees-low-ground");
        assert!(settings_from(&vars).is_err());
        vars.insert("BENCH_SCENARIO", "pyrenees-low-ground/0123");
        assert!(settings_from(&vars).is_err());
    }

    #[test]
    fn the_readback_bound_has_no_default() {
        let mut vars = vars();
        vars.remove("BENCH_READBACK_BYTES_MAX");
        assert!(settings_from(&vars).is_err());
    }

    #[test]
    fn the_runner_is_given_the_engine_the_image_was_built_from() {
        let settings = settings_from(&vars()).expect("the environment above is complete");
        let args = settings.runner_args(
            Path::new("/work/scenarios/s/d"),
            Path::new("/work/corridors/c/d"),
            Path::new("/work/store"),
        );
        let joined = args.join(" ");
        assert!(joined.starts_with("run /work/scenarios/s/d /work/corridors/c/d /work/store"));
        assert!(joined.contains("--engine-version v0.22.0-3615d44c0a1b"));
        assert!(joined.contains("--commit 3615d44c0a1b00000000000000000000000000ab"));
        assert!(joined.contains("--readback-bytes-max 268435456"));
        assert!(!joined.contains("--seed"));
    }
}
