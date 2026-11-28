// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The budget's references: the real [`Budget`] on every scenario of
//! `budget_sim` and on a fixed corpus of property scripts
//! (`budget_properties.rs`), digested step by step and compared with what
//! was recorded. They run in a job of their own, not in the tests.
//!
//! O1 began with a frozen copy of the engine before O1, driven beside the
//! real one. Before it was retired, it recorded what it produced on every
//! `budget_sim` run and on the corpus: per step, four digests ([`digest`])
//! — the decisions (digest and content, the statistics but `work`), the
//! ledger (with the audit's verdict and the tracked count), the views (the
//! residency and view of every tile the need names, the view of every
//! resource the step names), and the whole internal state
//! (`tuile_budget::snapshot`). A run folds them into one chain per part;
//! `recorded.txt` holds the chains every [`digest::CHECKPOINT`] steps and at
//! the run's end. The simulation's goldens (`goldens.txt`,
//! `pattern_goldens.txt`) and allocation ratchets (`alloc_ratchets.txt`)
//! are references of the same kind.
//!
//! # Three modes, one code
//!
//! The scenarios are the tests themselves: each module lists those that
//! run the budget through [`Lockstep::new`] or [`Lockstep::keyed`], and the
//! functions that compute a golden or a ratchet, in its `recorders!`. A
//! test runs in one of three [`Mode`]s:
//!
//! - [`Mode::Off`], under `cargo test` and nextest: the budget alone, no
//!   digest, no file read. The tests hold the invariants, the audit and
//!   their scenario's assertions, nothing else.
//! - [`Mode::Check`], the CI's `reference` job: every recorder, its digests
//!   compared with the recorded ones at every checkpoint and at its end; the
//!   first difference panics with the run, the steps between the last
//!   matching checkpoint and this one, and the parts that differ.
//! - [`Mode::Record`], the `bless-budget-references` workflow: every
//!   recorder, its digests, goldens and ratchets written.
//!
//! The two last are [`run`], from each binary's ignored `reference` test,
//! through one command: `scripts/budget-reference.sh check|record`.
//! Recording again is for a deliberate, documented change of behaviour
//! only, reviewed as such: the workflow commits nothing, its patch is read
//! and committed with the reason.

// Not every binary that includes the harness uses all of it.
#![allow(dead_code)]

pub mod digest;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use digest::{Chains, Feed};
use tuile_budget::{
    cost::Cost, AuditError, Budget, BudgetConfig, Bytes, Class, ConfigError, Decisions, Failure,
    FrameInput, Generation, LayerId, Micros, NeedSet, Pressure, Released, ResourceId, Thermal,
};

/// The real budget, and its run of the reference when one is checked or
/// recorded ([`Mode`]): under the tests, the budget alone. Reads go to it
/// (`Deref`); every mutation goes through the methods below, which fold
/// what the reference recorded of them.
#[derive(Debug)]
pub struct Lockstep {
    /// The budget under test.
    pub real: Budget,
    /// Steps taken so far.
    pub steps: u64,
    /// The run's check against the reference, or its recording; `None`
    /// under the tests ([`Mode::Off`]), for the bench and for random
    /// scripts ([`Lockstep::unchecked`]).
    run: Option<Run>,
}

impl std::ops::Deref for Lockstep {
    type Target = Budget;
    fn deref(&self) -> &Budget {
        &self.real
    }
}

/// A run's key, its chains, and what it is checked against or records.
#[derive(Debug)]
struct Run {
    key: String,
    chains: Chains,
    /// The recorded checkpoints of the run, in order (checking).
    expected: Option<Vec<(String, Chains)>>,
    /// The last checkpoint matched, in steps.
    matched: u64,
    /// The lines written (recording).
    lines: Vec<String>,
}

impl Run {
    fn new(key: String) -> Option<Self> {
        assert!(
            !key.contains('\t') && !key.contains('\n'),
            "a run's key is one field"
        );
        let expected = match mode() {
            Mode::Off => {
                registered_here();
                return None;
            }
            Mode::Record => None,
            Mode::Check => Some(expected_of(&key).unwrap_or_else(|| {
                panic!(
                    "reference: run {key} is not in the recorded reference: its test was \
                     added or changed since the last recording; {RECORD_AGAIN}"
                )
            })),
        };
        Some(Run {
            key,
            chains: Chains::default(),
            expected,
            matched: 0,
            lines: Vec::new(),
        })
    }

    /// The checkpoint `at` (`00000256`, `end:00000300`): recorded, or
    /// compared with the reference.
    fn checkpoint(&mut self, at: &str, steps: u64) {
        let c = self.chains.0;
        if mode() == Mode::Record {
            self.lines.push(format!(
                "{}\t{at}\t{:016x} {:016x} {:016x} {:016x}",
                self.key, c[0], c[1], c[2], c[3]
            ));
            return;
        }
        let Some(expected) = &self.expected else {
            return;
        };
        let want = expected.iter().find(|(a, _)| a == at);
        match want {
            Some((_, w)) if *w == self.chains => self.matched = steps,
            Some((_, w)) => panic!(
                "reference: run {}: steps {}..={steps} diverge from the recorded reference; \
                 differing: {}; {RECORD_AGAIN}",
                self.key,
                self.matched + 1,
                self.chains.differing(w).join(", ")
            ),
            None => {
                let end = expected.last().map_or("?", |(a, _)| a.as_str());
                panic!(
                    "reference: run {}: {at} is not recorded (the recorded run ends at {end}): \
                     the run took another number of steps; {RECORD_AGAIN}",
                    self.key
                )
            }
        }
    }
}

/// Where the recorded reference lives.
pub fn recorded_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference/recorded.txt")
}

/// Where each run writes its lines while the reference is recorded, before
/// they are assembled into [`recorded_path`] (`assemble`): a directory of
/// the system's temporary one, to empty before recording.
pub fn parts_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("tuile-budget-reference-parts")
}

/// What to do when a reference no longer holds, in every message that
/// says so.
pub const RECORD_AGAIN: &str = "if the change of behaviour is deliberate, record the \
    references again (`gh workflow run bless-budget-references.yml -f ref=<branch>`, or \
    `scripts/budget-reference.sh record`) and commit the patch with the reason";

/// How a run of the budget meets the references.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Not at all: the tests.
    Off,
    /// Compared with the recorded references: the `reference` job.
    Check,
    /// Written: the bless.
    Record,
}

thread_local! {
    /// The mode of the runs made on this thread, which [`run`] sets on the
    /// threads it starts.
    static MODE: Cell<Mode> = const { Cell::new(Mode::Off) };
    /// A step at which [`Lockstep`] perturbs its chains: the divergence
    /// the self-test injects (`the_reference_check_finds_a_divergence`).
    static INJECT: Cell<Option<u64>> = const { Cell::new(None) };
    /// The reference a self-test checks against, in place of the file.
    static EXPECTED: RefCell<Option<BTreeMap<String, Vec<(String, Chains)>>>> =
        const { RefCell::new(None) };
    /// Where a self-test's recording goes, in place of the parts directory.
    static CAPTURED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// The mode of the runs made on this thread.
pub fn mode() -> Mode {
    MODE.with(Cell::get)
}

/// Whether the runs made on this thread record: goldens and ratchets are
/// written ([`golden`]).
pub fn recording() -> bool {
    mode() == Mode::Record
}

/// A golden or ratchet file, as recorded: written with `got` first when
/// recording.
pub fn golden(path: &std::path::Path, got: &str) -> String {
    if recording() {
        std::fs::write(path, got).expect("a golden written");
    }
    std::fs::read_to_string(path).expect("a golden recorded")
}

/// The recorded checkpoints of the run `key`: the self-test's, or the
/// file's.
fn expected_of(key: &str) -> Option<Vec<(String, Chains)>> {
    EXPECTED.with(|e| match &*e.borrow() {
        Some(runs) => runs.get(key).cloned(),
        None => recorded().get(key).cloned(),
    })
}

/// Parses recorded lines, by run: each run's checkpoints, in order.
fn parse(text: &str) -> BTreeMap<String, Vec<(String, Chains)>> {
    let mut runs: BTreeMap<String, Vec<(String, Chains)>> = BTreeMap::new();
    for line in text.lines() {
        let mut f = line.split('\t');
        let (Some(key), Some(at), Some(c)) = (f.next(), f.next(), f.next()) else {
            panic!("reference: a malformed line: {line}");
        };
        let mut chains = Chains::default();
        let mut parts = c.split(' ');
        for x in &mut chains.0 {
            *x = parts
                .next()
                .and_then(|p| u64::from_str_radix(p, 16).ok())
                .unwrap_or_else(|| panic!("reference: a malformed line: {line}"));
        }
        runs.entry(key.to_owned())
            .or_default()
            .push((at.to_owned(), chains));
    }
    runs
}

/// The recorded reference, by run: each run's checkpoints, in order.
fn recorded() -> &'static BTreeMap<String, Vec<(String, Chains)>> {
    static RECORDED: OnceLock<BTreeMap<String, Vec<(String, Chains)>>> = OnceLock::new();
    RECORDED.get_or_init(|| parse(&std::fs::read_to_string(recorded_path()).unwrap_or_default()))
}

/// The key of a run made on this thread: the test's name (libtest names a
/// test's thread after it), and the how-manyth run of the test it is.
pub fn thread_key(prefix: &str) -> String {
    thread_local! {
        static RUNS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    let name = std::thread::current()
        .name()
        .map(str::to_owned)
        .filter(|n| n != "main")
        .expect(
            "the recorded reference keys a run by its test's thread name: run the tests \
             with libtest's threads (not --test-threads=1)",
        );
    let n = RUNS.with(|r| {
        let n = r.get();
        r.set(n + 1);
        n
    });
    format!("{prefix}/{name}#{n}")
}

/// A recorder: the module it is in (`module_path!()`), its name, and the
/// function, a test of the module or the computation of a golden.
pub type Recorder = (&'static str, &'static str, fn());

/// Declares a module's recorders as its `RECORDERS`: the tests that run the
/// budget through [`Lockstep::new`] or [`Lockstep::keyed`], and the
/// functions that compute a golden or a ratchet ([`golden`]) through them.
/// They are what the `reference` job checks and the bless records, and
/// nothing else. A test that runs a `Lockstep` without being listed fails
/// in the tests (`registered_here`); a recorder whose runs are not
/// recorded, or a recorded run whose test is not listed, fails the check.
macro_rules! recorders {
    ($($test:ident),* $(,)?) => {
        /// The recorders of this module (`reference::recorders!`).
        #[cfg(test)]
        pub(crate) const RECORDERS: &[crate::reference::Recorder] =
            &[$((module_path!(), stringify!($test), $test as fn())),*];
    };
}
pub(crate) use recorders;

/// A recorder's name, as libtest names a test and its thread: its module
/// path without the binary's name, then its own name. Its runs' keys are
/// made of it ([`thread_key`]).
pub fn test_name(&(module, name, _): &Recorder) -> String {
    match module.split_once("::") {
        Some((_, path)) => format!("{path}::{name}"),
        None => name.to_owned(),
    }
}

/// Fails, under the tests, when the test running is not a recorder of its
/// binary (`crate::REFERENCE_RECORDERS`): the reference would never check
/// the runs it makes.
fn registered_here() {
    let here = std::thread::current().name().map(str::to_owned);
    let listed = crate::REFERENCE_RECORDERS
        .iter()
        .copied()
        .flatten()
        .any(|r| Some(test_name(r)) == here);
    assert!(
        listed,
        "reference: the test {} runs a checked budget (Lockstep::new, Lockstep::keyed, \
         Sim::new) but is in no `recorders!`, so no reference covers it: list it in its \
         module's `recorders!` and record the references again, or run the budget unchecked \
         (Lockstep::unchecked, Sim::unchecked)",
        here.as_deref().unwrap_or("?")
    );
}

/// Holds a binary's recorders to the recorded reference: every run of the
/// reference this binary owns (`owner` names its test from its key, `None`
/// for another binary's) is a recorder's, and every recorder recorded one.
fn every_recorded_run_is_registered(
    recorders: &[&[Recorder]],
    owner: &dyn Fn(&str) -> Option<String>,
) {
    let registered: BTreeSet<String> = recorders
        .iter()
        .flat_map(|m| m.iter().map(test_name))
        .collect();
    let recorded: BTreeSet<String> = recorded().keys().filter_map(|k| owner(k)).collect();
    let unlisted: Vec<&String> = recorded.difference(&registered).collect();
    assert!(
        unlisted.is_empty(),
        "reference: runs of these tests are recorded but the tests are in no `recorders!`: \
         {unlisted:?}; {RECORD_AGAIN}"
    );
    let idle: Vec<&String> = registered.difference(&recorded).collect();
    assert!(
        idle.is_empty(),
        "reference: these recorders have no recorded run: {idle:?}; {RECORD_AGAIN}"
    );
}

/// The test that recorded a `sim/` key ([`thread_key`]): its name, before
/// the run's number.
pub fn sim_owner(key: &str) -> Option<&str> {
    key.strip_prefix("sim/")
        .and_then(|k| k.rsplit_once('#'))
        .map(|(name, _)| name)
}

/// What a panic said.
fn panic_message(e: &(dyn std::any::Any + Send)) -> String {
    e.downcast_ref::<String>()
        .cloned()
        .or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "a panic without a message".to_owned())
}

/// Runs `f` as `name` in `mode`, on a thread of its own named `name`, as
/// libtest runs a test (its runs keyed by it, [`thread_key`]), with a
/// divergence injected at step `inject`: its panic's message, if it panics.
fn run_as(name: &str, mode: Mode, inject: Option<u64>, f: fn()) -> Result<(), String> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            MODE.with(|m| m.set(mode));
            INJECT.with(|i| i.set(inject));
            f();
        })
        .expect("a recorder's thread")
        .join()
        .map_err(|e| panic_message(&*e))
}

/// Checks or records every one of `recorders` ([`Mode::Check`],
/// [`Mode::Record`]), in parallel, a thread per core, in the order given
/// (the longest first, so the run ends with them): each recorder on a
/// thread of its own named after it, as libtest runs a test. Each prints a
/// line as it ends. Every recorder runs, whatever the others do; then the
/// failures, all of them, panic, with what to do. When checking, the
/// recorders are first held to the recorded reference
/// ([`every_recorded_run_is_registered`], `owner` as there).
pub fn run(recorders: &[&[Recorder]], mode: Mode, owner: &dyn Fn(&str) -> Option<String>) {
    assert_ne!(mode, Mode::Off, "reference: run checks or records");
    if mode == Mode::Check {
        every_recorded_run_is_registered(recorders, owner);
    }
    let jobs: Vec<Recorder> = recorders.iter().copied().flatten().copied().collect();
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(jobs.len().max(1));
    eprintln!(
        "reference: {mode:?}: {} recorders on {threads} threads",
        jobs.len()
    );
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed = std::sync::Mutex::new(Vec::new());
    let begun = std::time::Instant::now();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(r) = jobs.get(i) else {
                    break;
                };
                let name = test_name(r);
                let clock = std::time::Instant::now();
                let outcome = run_as(&name, mode, None, r.2);
                let secs = clock.elapsed().as_secs_f64();
                let status = if outcome.is_ok() { "PASS" } else { "FAIL" };
                eprintln!(
                    "reference: {status} [{secs:>8.3}s] ({:>3}/{}) {name}",
                    i + 1,
                    jobs.len()
                );
                if let Err(why) = outcome {
                    failed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(format!("{name}: {why}"));
                }
            });
        }
    });
    let failed = failed
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    eprintln!(
        "reference: {mode:?}: {} recorders in {:.1} s, {} failed",
        jobs.len(),
        begun.elapsed().as_secs_f64(),
        failed.len()
    );
    assert!(
        failed.is_empty(),
        "reference: {} of {} recorders failed:\n{}\n{RECORD_AGAIN}",
        failed.len(),
        jobs.len(),
        failed.join("\n")
    );
}

/// The mode [`run`] is asked for: `TUILE_REFERENCE=check|record`.
pub fn mode_from_env() -> Mode {
    match std::env::var("TUILE_REFERENCE").as_deref() {
        Ok("check") => Mode::Check,
        Ok("record") => Mode::Record,
        other => panic!(
            "reference: TUILE_REFERENCE is {other:?}: check or record \
             (scripts/budget-reference.sh check|record)"
        ),
    }
}

/// The self-test of the comparison: `f`, run as `name`, recorded (in
/// memory), then checked against that recording, which holds, then
/// checked with a divergence injected at step `at`, which must be found.
/// The second check's failure, which the caller reads.
pub fn self_test(name: &str, f: fn(), at: u64) -> String {
    let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&lines);
    let recorded = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            MODE.with(|m| m.set(Mode::Record));
            CAPTURED.with(|c| *c.borrow_mut() = Some(Vec::new()));
            f();
            let got = CAPTURED.with(|c| c.borrow_mut().take()).unwrap_or_default();
            sink.lock().expect("the lines").extend(got);
        })
        .expect("the self-test's thread")
        .join();
    assert!(
        recorded.is_ok(),
        "reference: the self-test's recording failed"
    );
    let text = lines.lock().expect("the lines").join("\n");
    assert!(
        !text.is_empty(),
        "reference: the self-test recorded nothing"
    );
    let check = |inject: Option<u64>| {
        let runs = parse(&text);
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                MODE.with(|m| m.set(Mode::Check));
                INJECT.with(|i| i.set(inject));
                EXPECTED.with(|e| *e.borrow_mut() = Some(runs));
                f();
            })
            .expect("the self-test's thread")
            .join()
            .map_err(|e| panic_message(&*e))
    };
    if let Err(why) = check(None) {
        panic!("reference: the self-test does not hold against its own recording: {why}");
    }
    match check(Some(at)) {
        Ok(()) => panic!("reference: a divergence injected at step {at} was not found"),
        Err(why) => why,
    }
}

/// Joins every run's lines, by key, into the recorded reference.
pub fn assemble() -> usize {
    let mut runs: Vec<(String, String)> = std::fs::read_dir(parts_dir())
        .expect("recorded parts")
        .map(|e| {
            let text = std::fs::read_to_string(e.expect("a part").path()).expect("a part");
            let key = text.split('\t').next().unwrap_or_default().to_owned();
            (key, text)
        })
        .collect();
    runs.sort();
    let mut out = String::new();
    for (_, text) in &runs {
        out.push_str(text);
    }
    std::fs::write(recorded_path(), out).expect("the recorded reference written");
    runs.len()
}

impl Drop for Lockstep {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let Some(mut run) = self.run.take() else {
            return;
        };
        run.checkpoint(&format!("end:{:08}", self.steps), self.steps);
        if mode() == Mode::Record {
            let captured = CAPTURED.with(|c| {
                c.borrow_mut()
                    .as_mut()
                    .map(|lines| lines.extend(run.lines.iter().cloned()))
                    .is_some()
            });
            if captured {
                return;
            }
            let dir = parts_dir();
            std::fs::create_dir_all(&dir).expect("the parts directory");
            let name = format!("{:016x}.txt", digest::of(run.key.as_bytes()));
            let mut text = run.lines.join("\n");
            text.push('\n');
            std::fs::write(dir.join(name), text).expect("a run's part written");
        }
    }
}

impl Lockstep {
    /// The budget on `cfg`, its run keyed by its test's thread.
    pub fn new(cfg: BudgetConfig) -> Result<Self, ConfigError> {
        Ok(Lockstep {
            real: Budget::new(cfg)?,
            steps: 0,
            run: Run::new(thread_key("sim")),
        })
    }

    /// The budget on `cfg`, its run keyed `key` (not by its thread): for a
    /// fixed corpus run from one test.
    pub fn keyed(cfg: BudgetConfig, key: String) -> Result<Self, ConfigError> {
        Ok(Lockstep {
            real: Budget::new(cfg)?,
            steps: 0,
            run: Run::new(key),
        })
    }

    /// The budget alone, unchecked: for the bench
    /// (`benches/budget_decide.rs`) and for random scripts, which no
    /// recording covers.
    pub fn unchecked(cfg: BudgetConfig) -> Result<Self, ConfigError> {
        Ok(Lockstep {
            real: Budget::new(cfg)?,
            steps: 0,
            run: None,
        })
    }

    /// One step, checked: a step given the whole need.
    pub fn decide(&mut self, input: FrameInput<'_>) -> Decisions {
        let tuile_budget::NeedInput::Full(need) = input.need else {
            panic!("lockstep: a delta step goes through decide_delta, with its whole need");
        };
        self.decide_with(input, need, |b, i| (b.decide(i), ())).0
    }

    /// One step, checked: the budget is given `input` (whole or a delta);
    /// `need` is the whole need it stands for, whose tiles' views count.
    pub fn decide_delta(&mut self, input: FrameInput<'_>, need: &NeedSet) -> Decisions {
        self.decide_with(input, need, |b, i| (b.decide(i), ())).0
    }

    /// One step, checked; `run` makes the budget's call, so a caller can
    /// measure it (time, heap) without counting the check's.
    pub fn decide_with<R>(
        &mut self,
        input: FrameInput<'_>,
        need: &NeedSet,
        run: impl FnOnce(&mut Budget, FrameInput<'_>) -> (Decisions, R),
    ) -> (Decisions, R) {
        let (d, r) = run(&mut self.real, input);
        self.folded(need, &d);
        (d, r)
    }

    /// One step, checked, written into `out` as the host does
    /// (`Budget::decide_into`: `out` emptied, its buffers kept); `run` makes
    /// the budget's call, so a caller can measure it without counting the
    /// check's.
    pub fn decide_into_with<R>(
        &mut self,
        input: FrameInput<'_>,
        need: &NeedSet,
        out: &mut Decisions,
        run: impl FnOnce(&mut Budget, FrameInput<'_>, &mut Decisions) -> R,
    ) -> R {
        let r = run(&mut self.real, input, out);
        self.folded(need, out);
        r
    }

    /// A step was taken, deciding `d`: its digests folded, the checkpoint
    /// compared when due.
    fn folded(&mut self, need: &NeedSet, d: &Decisions) {
        self.steps += 1;
        if let Some(rn) = &mut self.run {
            rn.chains.fold(parts(&self.real, need, d));
            if INJECT.with(Cell::get) == Some(self.steps) {
                rn.chains.0[0] ^= 1;
            }
            if self.steps.is_multiple_of(digest::CHECKPOINT) {
                rn.checkpoint(&format!("{:08}", self.steps), self.steps);
            }
        }
    }

    /// A load finished decoding.
    pub fn on_loaded(&mut self, r: ResourceId, gen: Generation, cost: Cost) {
        self.real.on_loaded(r, gen, cost);
    }

    /// A load failed.
    pub fn on_failed(&mut self, r: ResourceId, gen: Generation, why: Failure) {
        self.real.on_failed(r, gen, why);
    }

    /// A local read missed.
    pub fn on_store_miss(&mut self, r: ResourceId, gen: Generation) {
        self.real.on_store_miss(r, gen);
    }

    /// An upload acknowledged.
    pub fn on_drawable(&mut self, r: ResourceId, gen: Generation, actual: Bytes) {
        self.real.on_drawable(r, gen, actual);
    }

    /// A compression in place acknowledged (CB9).
    pub fn on_compressed(&mut self, r: ResourceId, gen: Generation, actual: Bytes) {
        self.real.on_compressed(r, gen, actual);
    }

    /// An upload dropped.
    pub fn on_discarded(&mut self, r: ResourceId, gen: Generation) {
        self.real.on_discarded(r, gen);
    }

    /// A content epoch.
    pub fn new_epoch(&mut self, class: Class, layer: Option<LayerId>) {
        self.real.new_epoch(class, layer);
    }

    /// The memory signal.
    pub fn set_pressure(&mut self, p: Pressure) {
        self.real.set_pressure(p);
    }

    /// The thermal state.
    pub fn set_thermal(&mut self, t: Thermal) {
        self.real.set_thermal(t);
    }

    /// A new total.
    pub fn retarget(&mut self, total: Bytes) {
        self.real.retarget(total);
    }

    /// Another specification, from the next step.
    #[allow(dead_code)]
    pub fn specify(
        &mut self,
        s: tuile_budget::Specification,
    ) -> Result<(), tuile_budget::SpecError> {
        self.real.specify(s)
    }

    /// Arrivals applied ahead of the step; the ledger folded.
    pub fn apply_arrivals(&mut self, now: Micros) {
        self.real.apply_arrivals(now);
        if let Some(rn) = &mut self.run {
            let b = &self.real;
            rn.chains.fold([
                0,
                digest::ledger(&b.ledger(), &b.audit(), b.tracked()),
                0,
                0,
            ]);
        }
    }

    /// Batch release; what it let go of, the ledger and the state folded.
    pub fn release_beyond(&mut self, target: Bytes) -> Released {
        let a = self.real.release_beyond(target);
        if let Some(rn) = &mut self.run {
            let b = &self.real;
            rn.chains.fold([
                digest::of(&(&a.gpu, &a.decoded)),
                digest::ledger(&b.ledger(), &b.audit(), b.tracked()),
                0,
                digest::of(&b.snapshot()),
            ]);
        }
        a
    }

    /// Drops the step buffers.
    pub fn release_scratch(&mut self) {
        self.real.release_scratch();
    }

    /// The audit.
    pub fn audit_both(&self) -> Result<(), AuditError> {
        self.real.audit()
    }
}

/// A step's four parts ([`digest`]): its decisions, its ledger, the
/// residency and views of every tile the need names and of every resource
/// the step names, its whole internal state.
fn parts(b: &Budget, need: &NeedSet, d: &Decisions) -> [u64; 4] {
    let mut views = digest::Fnv::default();
    let res = b.residency();
    for (_, t, _) in need.entries() {
        (res.resident(t), res.drawable(t), res.loaded(t)).feed(&mut views);
        let r = ResourceId::Mesh(t);
        digest::feed_view(&mut views, r, b.resource(r).map(view_fields));
    }
    for r in named(d) {
        digest::feed_view(&mut views, r, b.resource(r).map(view_fields));
    }
    [
        digest::decisions(d),
        digest::ledger(&b.ledger(), &b.audit(), b.tracked()),
        views.finish(),
        digest::of(&b.snapshot()),
    ]
}

/// Every resource a step names: drawn meshes and the drapes they wear,
/// starts, deliveries, evictions, releases.
fn named(d: &Decisions) -> impl Iterator<Item = ResourceId> + '_ {
    d.draw
        .items
        .iter()
        .flat_map(|i| std::iter::once(i.mesh).chain(i.drapes.iter().map(|x| x.resource)))
        .chain(d.start.iter().map(|s| s.resource))
        .chain(d.deliver.iter().map(|(r, _)| *r))
        .chain(d.evict.iter().copied())
        .chain(d.release.iter().copied())
}

fn view_fields(v: tuile_budget::ResourceView) -> digest::ViewFields {
    (
        v.state,
        v.tier,
        v.gen,
        v.gpu,
        v.decoded,
        v.protected,
        v.urgency,
        v.priority,
    )
}
