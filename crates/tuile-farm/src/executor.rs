// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Where a production's units run ([`crate::produce::Executor`]): another
//! process on this machine, or a Cloud Run job's execution, one a unit.
//!
//! ```text
//! dispatch ──unit──► LocalProcess   <program> <args…> --unit render:1-450/1-450
//!          ──unit──► CloudRun       an execution of <job>, one task, the same arguments
//! ```
//!
//! Either way the unit is the production's own command run with `--unit`
//! (`tuile-film-produce … --unit <unit>`), and its attempt's name is in its
//! environment ([`ATTEMPT`]). What it makes it puts in the run store, which
//! both sides read: nothing comes back through the executor but whether the
//! unit ended well. A unit that outlives the time it is given is ended — a
//! process killed, an execution cancelled — and fails, to be tried again.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;

use crate::jobs::{default_tokens, HttpTransport, JobsApi};
use crate::produce::{Executor, Failed, Unit, ATTEMPT};

/// The flag a unit is named after on the production's command line.
pub const UNIT_FLAG: &str = "--unit";

/// Units run as processes on this machine: `program`, its `args`, then
/// `--unit <unit>`, with `env` added to this process's environment. As many
/// run at once as the production asks for; their output is this process's.
#[derive(Debug, Clone)]
pub struct LocalProcess {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

#[async_trait]
impl Executor for LocalProcess {
    async fn run(&self, unit: Unit, attempt: &str, within: Option<Duration>) -> Result<(), Failed> {
        let name = self.program.display();
        let mut child = tokio::process::Command::new(&self.program)
            .args(&self.args)
            .arg(UNIT_FLAG)
            .arg(unit.to_string())
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env(ATTEMPT, attempt)
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Failed::once(format!("{name}: {e}")))?;
        let waited = match within {
            Some(within) => match tokio::time::timeout(within, child.wait()).await {
                Ok(waited) => waited,
                Err(_) => {
                    let _ = child.kill().await;
                    return Err(Failed::once(format!(
                        "{unit} had not ended in {} s: it was killed",
                        within.as_secs()
                    )));
                }
            },
            None => child.wait().await,
        };
        match waited {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(Failed::once(format!("{unit}: {name} ended with {status}"))),
            Err(e) => Err(Failed::once(format!("{unit}: {name}: {e}"))),
        }
    }
}

/// Units run as executions of a Cloud Run job, one task each: the job's
/// container given `args` then `--unit <unit>`, and `env`. The job's image
/// is the production's command; its definition is not changed. Its state is
/// asked every `poll`.
pub struct CloudRun {
    pub jobs: JobsApi,
    pub job: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub poll: Duration,
}

impl CloudRun {
    /// Executions of `job` in the project and region the environment names
    /// (`TUILE_GCP_PROJECT`, `TUILE_GCP_REGION`), with the workstation's or
    /// the service account's tokens ([`crate::jobs::default_tokens`]).
    pub fn from_env(
        job: &str,
        args: Vec<String>,
        env: Vec<(String, String)>,
        poll: Duration,
    ) -> Result<Self, String> {
        let var = |name: &str, what: &str| {
            std::env::var(name).map_err(|_| format!("{name} is not set: {what}"))
        };
        let project = var(
            "TUILE_GCP_PROJECT",
            "the Google Cloud project that runs the job",
        )?;
        let region = var("TUILE_GCP_REGION", "the region the job is defined in")?;
        let transport = Arc::new(HttpTransport::new().map_err(|e| e.to_string())?);
        let tokens = default_tokens().map_err(|e| e.to_string())?;
        Ok(Self {
            jobs: JobsApi::new(
                transport,
                tokens,
                "https://run.googleapis.com/v2",
                &project,
                &region,
            ),
            job: job.to_string(),
            args,
            env,
            poll,
        })
    }
}

#[async_trait]
impl Executor for CloudRun {
    async fn run(&self, unit: Unit, attempt: &str, within: Option<Duration>) -> Result<(), Failed> {
        let mut args = self.args.clone();
        args.extend([UNIT_FLAG.to_string(), unit.to_string()]);
        let mut env = self.env.clone();
        env.push((ATTEMPT.to_string(), attempt.to_string()));
        let failed = |e: crate::jobs::JobsError| Failed::once(format!("{unit}: {e}"));
        let name = self
            .jobs
            .run_with_args(&self.job, &env, Some(&args), 1, false)
            .await
            .map_err(failed)?
            .ok_or_else(|| Failed::once(format!("{unit}: no execution was started")))?;
        let began = Instant::now();
        loop {
            tokio::time::sleep(self.poll).await;
            let execution = self.jobs.execution(&name).await.map_err(failed)?;
            if execution.done() {
                return match execution.succeeded_count >= 1 && execution.bad() == 0 {
                    true => Ok(()),
                    false => Err(Failed::once(format!("{unit}: {}", execution.line()))),
                };
            }
            if let Some(within) = within.filter(|within| began.elapsed() >= *within) {
                let _ = self.jobs.cancel(&name).await;
                return Err(Failed::once(format!(
                    "{unit} had not ended in {} s: {} was cancelled",
                    within.as_secs(),
                    execution.short()
                )));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{Method, TokenSource, Transport};
    use std::sync::Mutex;

    /// Answers from a script, one per call, and keeps what was asked.
    struct Scripted {
        answers: Mutex<Vec<(u16, String)>>,
        asked: Mutex<Vec<(Method, String, String)>>,
    }

    #[async_trait]
    impl Transport for Scripted {
        async fn send(
            &self,
            method: Method,
            url: &str,
            _bearer: &str,
            body: Option<Vec<u8>>,
        ) -> Result<(u16, Vec<u8>), String> {
            let body = String::from_utf8(body.unwrap_or_default()).unwrap_or_default();
            self.asked
                .lock()
                .expect("lock")
                .push((method, url.to_string(), body));
            let (status, text) = self.answers.lock().expect("lock").remove(0);
            Ok((status, text.into_bytes()))
        }
    }

    struct Token;

    #[async_trait]
    impl TokenSource for Token {
        async fn token(&self, _fresh: bool) -> crate::jobs::Result<String> {
            Ok("t".into())
        }
    }

    fn cloud(answers: &[(u16, &str)]) -> (CloudRun, Arc<Scripted>) {
        let script = Arc::new(Scripted {
            answers: Mutex::new(answers.iter().map(|(s, t)| (*s, t.to_string())).collect()),
            asked: Mutex::new(Vec::new()),
        });
        let jobs = JobsApi::new(
            script.clone(),
            Arc::new(Token),
            "https://jobs.test/v2",
            "p",
            "r",
        )
        .with_retry(Duration::ZERO, 2);
        let run = CloudRun {
            jobs,
            job: "film-units".into(),
            args: vec!["store:t.mcap".into(), "--fps".into(), "25".into()],
            env: vec![("A".into(), "1".into())],
            poll: Duration::from_millis(1),
        };
        (run, script)
    }

    const STARTED: &str =
        r#"{"metadata":{"name":"projects/p/locations/r/jobs/film-units/executions/e-1"}}"#;
    const RUNNING: &str = r#"{"name":"projects/p/locations/r/jobs/film-units/executions/e-1","taskCount":1,"runningCount":1}"#;
    const SUCCEEDED: &str = r#"{"name":"projects/p/locations/r/jobs/film-units/executions/e-1","taskCount":1,"succeededCount":1,"completionTime":"2026-12-28T12:00:00Z"}"#;
    const FAILED: &str = r#"{"name":"projects/p/locations/r/jobs/film-units/executions/e-1","taskCount":1,"failedCount":1,"completionTime":"2026-12-28T12:00:00Z"}"#;

    /// One execution of one task a unit: the production's arguments, then
    /// the unit; its attempt in the environment; followed to its end.
    #[tokio::test]
    async fn a_unit_is_one_execution_of_one_task_followed_to_its_end() {
        let unit: Unit = "render:1-450/1-150".parse().expect("unit");
        let (run, script) = cloud(&[(200, STARTED), (200, RUNNING), (200, SUCCEEDED)]);
        run.run(unit, "render-1-1", None).await.expect("done");
        let asked = script.asked.lock().expect("lock").clone();
        assert_eq!(asked.len(), 3);
        assert!(
            asked[0].1.ends_with("/jobs/film-units:run"),
            "{}",
            asked[0].1
        );
        let body: serde_json::Value = serde_json::from_str(&asked[0].2).expect("json");
        let overrides = &body["overrides"];
        assert_eq!(overrides["taskCount"], 1);
        let container = &overrides["containerOverrides"][0];
        assert_eq!(
            container["args"],
            serde_json::json!([
                "store:t.mcap",
                "--fps",
                "25",
                "--unit",
                "render:1-450/1-150"
            ])
        );
        let env = container["env"].as_array().expect("env");
        assert!(env.contains(&serde_json::json!({"name": "A", "value": "1"})));
        assert!(env.contains(&serde_json::json!({"name": ATTEMPT, "value": "render-1-1"})));

        let (run, _) = cloud(&[(200, STARTED), (200, FAILED)]);
        let failed = run.run(unit, "render-1-2", None).await.expect_err("failed");
        assert_eq!(failed.retry, crate::produce::Retry::Same);
    }

    /// An execution that outlives the time its unit is given is cancelled.
    #[tokio::test]
    async fn a_unit_that_outlives_its_time_has_its_execution_cancelled() {
        let (run, script) = cloud(&[(200, STARTED), (200, RUNNING), (200, "{}")]);
        let failed = run
            .run(Unit::Shared, "shared-1", Some(Duration::ZERO))
            .await
            .expect_err("cancelled");
        assert!(failed.why.contains("cancelled"), "{}", failed.why);
        let asked = script.asked.lock().expect("lock").clone();
        assert!(
            asked[2].1.ends_with("/executions/e-1:cancel"),
            "{}",
            asked[2].1
        );
    }
}
