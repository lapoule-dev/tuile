# 20 — Conventions

## Rust

- Edition 2021. MSRV pinned in the workspace `Cargo.toml` (`rust-version = "1.97"`, raised with the move to wgpu 30) and checked in CI by clippy on a pinned patch release (`msrv`, Rust 1.97.1, the last steps of the `static` job); every other job runs on stable.
- `cargo fmt` defaults; `clippy -D warnings` in CI.
- Workspace lints: `unsafe_code = "deny"` everywhere — an exception carries its justification in a comment; `clippy::unwrap_used` and `clippy::panic` warn, so CI denies them, and tests are exempt (`clippy.toml`).
- Errors: `thiserror` in the libs, `anyhow` allowed only in the binaries/examples.
- No `unwrap`/`expect` in the prod paths of the libs; `expect` tolerated in tests and examples with a message.
- Public API documented; `cargo doc --workspace --no-deps` builds with `-D warnings` in CI. Intra-doc links must resolve.
- Logging: `tracing` everywhere, never `println!` in the libs.
- **Wasm: stable crates only.** In any path compiled to wasm, rely as much as possible on stable, widely adopted and actively maintained crates (wasm-bindgen, web-sys, js-sys, gloo, getrandom with the `js` feature). No experimental, exotic pre-1.0 or poorly maintained crate without written justification in the PR.
- **A bug in a dependency is fixed in a fork**, not worked around: fork under `lapoule-dev`, a tested fix, the revision pinned in `Cargo.toml`.
- Naming: types and docs in English (international open source project).

## Licenses and headers

- Root: `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`.
- Header of each source file:
  ```rust
  // SPDX-License-Identifier: MIT OR Apache-2.0
  // Copyright (c) lapoule.dev
  ```
- Code ported from a third-party Apache-2.0 project (exceptional — prefer algorithmic inspiration, which creates no obligation): attribution comment at the head of the ported item + a line in `NOTICE` (project, source file, license).
- Fixtures: provenance and license noted in a README beside them (`crates/<crate>/tests/fixtures/README.md`). Refuse any fixture without a clear license.

## Git and PRs

- Conventional commits: `feat(core): ...`, `fix(viewer): ...`, `docs:`, `test:`, `chore:`, `ci:`.
- No assistant attribution in commit messages (no `Co-Authored-By` naming an assistant, no session links). A commit carrying one is refused by `.githooks/commit-msg` — enable it once per clone with `git config core.hooksPath .githooks` — and by the `commit-messages` CI job on every pull request.
- One PR = one topic. Milestones are split into reviewable PRs (< ~800 lines of diff excluding fixtures/snapshots).
- Each PR: description of the what/why; when it meets a roadmap criterion, tick it in `docs/03-roadmap.md` in the same PR.
- **Work in a git worktree**, one per topic, branched from `origin/main` — never in the main checkout.
- **One build directory per worktree.** Never share a `CARGO_TARGET_DIR` between two worktrees of this repository: cargo names artefacts by path relative to the workspace root, so two worktrees produce the same artefact names and one silently compiles against the other's sources. Delete the build directory once the PR is pushed; to save disk, `cargo clean` and remove worktrees, never share.
- **Dependent PRs are a stack** (GitHub's native stacked pull requests, the `gh stack` extension of the GitHub CLI) — never a branch silently based on another branch:
  - the bottom PR targets `main`; each PR above targets the branch of the one below;
  - every PR of a stack is reviewed on its own; merging a PR merges every PR below it, so a PR is merged only once all the PRs under it are approved;
  - merge bottom-up with the **merge commit** method only — never squash, never rebase-merge;
  - when `main` moves, rebase the whole stack — never merge `main` into a branch of the stack; a layer the rebase leaves empty is dropped;
  - a contributor's PR from a fork cannot join a stack: it is rebased onto `main` and merged on its own.
- Releases are cumulative and in order: a `chore: version X.Y.Z` PR, merged, then the tag. The tag triggers the release workflows — the viewer applications, and crates.io when it is turned on — which never tag or bump a version themselves: see `docs/releasing.md`.

## Tests

- Every public trait has tests; every parser is tested on real data.
- **A green suite is not proof.** Write the test in the same pull request as the behaviour, committed before it and pushed with it. Say plainly what a test does not cover.
- Never pipe a test, build or clippy run through `head` or `tail`: redirect the whole run to a file and grep it.
- **The integration tests are one binary, `tuile-tests`.** A test binary links the whole dependency graph of what it tests again (wgpu, naga, the engine), so one binary per test file, and then one per crate, still made the CI's test archive weigh gigabytes. The integration tests of the workspace are therefore compiled into **one** binary, `crates/tuile-tests` (its `tests/main.rs` is empty of tests; a file `tuile_<crate>.rs` beside it declares each gathered crate's targets with `#[path]`). A gathered crate keeps its own `[[test]]` target with `test = false`, so a plain `cargo test`/`nextest` builds it only in `tuile-tests`, while `cargo test -p <crate> --test <name>` still builds the crate's own binary when you work on that crate alone.
  - **Naming.** A test is `<crate>::<target>::<file>::<test>` (e.g. `tuile_wgpu::integration::sky::...`). A nextest filter selects it by that prefix: `binary_id(tuile-tests::integration) & test(/^tuile_wgpu::integration::sky::/)`. A test's leaf name is unchanged, so a filter written `test(/(^|::)name$/)` (the slow-tests filter) still matches.
  - **Adding a test file.** Declare it in its crate's `tests/main.rs` (`mod <file>;`) as before; because that `main.rs` is itself gathered, the new file compiles into `tuile-tests` automatically. `scripts/check-test-modules.py` fails the `static` job on a file declared nowhere, and on a `test = false` target that `tuile-tests` does not build.
  - **A shared test helper is a `publish = false` crate**, not a file `#[path]`-included into several test binaries: `tuile-terrain-fixtures` (the seam tests' made-up terrain) and `tuile-budget-fixtures` (the budget tests' builders). Included by `#[path]` into one binary, the same file would be loaded as a module twice (`clippy::duplicate_mod`) and its code compiled twice.
  - **A binary of its own** (a `[[test]]` of its Cargo.toml, left out of `tuile-tests`) only when it must: its own `#[global_allocator]` (tuile-bake `bake_memory`, `bake_memory_sites`), `harness = false` or its own `main` (tuile-terminal `start_failure`), its own `required-features` (tuile-scene `types`), a run that drives the crate's executables (`CARGO_BIN_EXE_*`: tuile-farm), tests that need a platform API not on every target (tuile-film-native), a run under another target (the `wasm` job's `--test`), or the budget simulation's archive, which takes its binaries by name.
- **Slow tests are tagged, not deleted.** A test that takes more than 10 s in a debug run and has no black-ground duty carries `#[ignore = "slow: <what it checks>, ~<N> s in debug; ..."]` (`slow: gpu: ...` when it needs a GPU adapter: they all run on every push to `main`), so `cargo nextest run` and the CI `test` job skip it; the `slow:` prefix tells it from the tests ignored for credentials, network, OS or as benches. Add it to the `slow` profile of `.config/nextest.toml` too, then run them all with `cargo nextest run --profile slow --run-ignored only --workspace`, or from GitHub Actions with the manually dispatched `slow-tests` workflow (the slow tests that do not render; the ones that render are the `gpu-tests` workflow, see below).
- **A wall-clock test runs alone.** A test that bounds a time it measures (a frame's cost on the render thread) measures the scheduler when the rest of the workspace runs beside it. Give it an override in `.config/nextest.toml` with `threads-required = "num-test-threads"`, so nextest runs nothing else while it runs, and `success-output = "final"`, so its measure is in every run's log; never loosen its bound to make a loaded run pass.
- **A render is a picture**: when a run produces a render, open it and look at it. Renders go to `videos/` (gitignored), with their parameters in `videos/README.md`.

## CI (GitHub Actions, `.github/workflows/ci.yml`)

**The pull request's checks are the proof of a branch.** Push the branch, open the pull request as a draft, read its checks, and mark it ready for review when all of them are green. No other run stands in for them: not a remote builder's (`scripts/test-on-builder.sh`), not a local one. Before a push, `cargo fmt --all --check` is the one check to run by hand. A new test is seen failing there too: push it before the behaviour, read its failure at its own assertion in the `test` job, then push the behaviour.

A pull request's run stops at its first red job (`stop-after-*` in `ci.yml`): the job that failed keeps its red cross, the run as a whole reads `cancelled`, and what the other jobs would have said is seen at the next push. Runs on `main` go to their end. Inside the `test` job every failure is still reported: the `ci` nextest profile has `fail-fast = false`, so that one push shows all the broken tests.

Four jobs on a pull request: `static`, `build` and `wasm` start together; `test` starts once `build` has made the archive it runs. `android` (5.) runs on every push to `main` only, like `gpu-tests`.
1. `static`: no assistant attribution in the pull request's commits, `cargo fmt --all --check`, the tests of `scripts/ci-store.py` and `scripts/check-test-modules.py` (`python3 -m unittest discover -s scripts -p 'test_*.py'`), every integration-test file in a test binary (`scripts/check-test-modules.py`), `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo doc --workspace --no-deps` with `-D warnings` (Linux, stable); then `cargo clippy --workspace --all-targets -- -D warnings` again on Rust 1.97.1, the pinned `rust-version`, last because selecting that toolchain holds for the rest of the job.
2. `build`: every test binary of the workspace, compiled **once**, in the `ci-test` profile, and packed into a nextest archive (`.github/actions/test-build`), put in the runner's object store by `scripts/ci-store.py`; then the doc tests, which nextest cannot archive. `ci-test` (`Cargo.toml`) optimises the dependencies and the crates the tests wait on, the rest of the workspace little, and keeps debug assertions and overflow checks on, so it runs exactly the tests a debug build runs.
3. `test`: the whole suite, run from that archive without compiling (`.github/actions/test-archive`, which gets it from the store), on Linux. The Linux image is pinned because it is also the Vulkan driver (lavapipe) the headless GPU tests render through; moving it is a deliberate change. The tests therefore run on another machine than the one that compiled them: a test that runs a binary of its own package reads its place at run time (`NEXTEST_BIN_EXE_<name>`, set by nextest) and falls back to `env!("CARGO_BIN_EXE_<name>")`, which is the build job's path and only right under a plain `cargo test`. The macOS job is paused, kept commented out in the workflow.
4. `wasm`: `cargo check --target wasm32-unknown-unknown` with `-D warnings` for every crate that claims wasm (budget, ground, core, web, wgpu, planetary, terrain, camera, atmosphere, scene, film, film-gpu, ui), clippy for the web shells, then the wasm build and bindings of `packages/tuile-viewer` (wasm-bindgen at the locked version), its typings, and a bundler build of `examples/web-viewer-vite`.
5. `android` (push to `main` only): the APK through `crates/tuile-viewer/android/build.sh` (a cross-build for `aarch64-linux-android`; no clippy there, so the lints of the android-only `cfg` code are not checked).

The test archive (about 1.0 GB a run) is packed twice: nextest writes it with zstd's default window, which sees one binary at a time, and `scripts/repack-archive.sh` writes it again with the widest window a stock zstd decoder reads unasked (128 MiB), which catches what the binaries repeat — three quarters of the archive's bytes are the line tables each of them carries for the same crates, and `debug = "line-tables-only"` is what puts the file and the line in a failing test's backtrace, so those bytes are packed, never dropped. Half a minute of the build job, a quarter off the archive and off every download of it; the script's header holds the measurements. It does not go through GitHub's artifacts, whose storage quota it exhausted: it goes through an S3 bucket of its own that the deployment provisions, at `test-archive/<owner>/<repo>/<run id>/test-archive.tar.zst`. The store is the runner's: its place and its credentials are in the runner's environment (`TUILE_CI_STORE_BUCKET`, `_REGION`, `_ENDPOINT`, `_KEY_ID` / `_SECRET`, else the compile cache's credentials and region), and no workflow names them, so a pull request from a fork, which GitHub gives no repository variable and no secret, finds the store like any other run; the order in which each setting is read is in the script's header. Keyed by the run id, not the attempt, so a re-run of only the failed test jobs finds it. It goes up as a multipart upload (32 MiB parts, four in flight, each sent again alone when it fails) and comes down resuming from the bytes received; a connection is given 10 s per address, and a failure names the phase it happened in, so a dead path to the store fails `check` in about a minute. Nothing deletes an archive: its lifetime is the bucket's expiry rule. Without a bucket or credentials, `build` fails in its first seconds with one line naming what the job must be given; there is no fallback to GitHub's artifacts.

No workflow sets the size it runs at: `CARGO_BUILD_JOBS`, `NEXTEST_TEST_THREADS` and `LP_NUM_THREADS` are the runner's own, from its environment, so a job runs at the size of the runner it lands on; where a runner sets none (a hosted runner), cargo, nextest and lavapipe each count the CPUs the job may use. Every Linux job prints the three values and its CPU count in its first step (`.github/actions/linux-host`).

Three suites run **on every push to `main` and on demand, never on a pull request** — each is minutes of CPU on the self-hosted runners, and most pull requests touch neither:

- `gpu-tests`: the slow headless GPU tests (`--run-ignored only`, filter from `scripts/slow-tests-filter.sh gpu`, rendered through lavapipe in the CI image). On `main` it is a job of `ci.yml`, run from the archive `build` has just made; on demand it is the `gpu-tests.yml` workflow, which makes its own with the same action;
- `slow-tests`: the slow tests that do not render (filter from `scripts/slow-tests-filter.sh cpu`). On `main` it is a job of `ci.yml`, run from the archive `build` has just made; on demand it is the `slow-tests.yml` workflow;
- `budget-sim`: the graphics budget's simulation and property tests (10,000 property cases), golden decision digests checked on Linux as on the Mac that recorded them, and the simulator's release-only tests (`aggressive`, `prediction`), which a build with the debug assertions on ignores. They need the budget compiled without its debug assertions, which the test archive is not: the budget's own checks rebuild its state at every step and count in a step's work. On `main`, `build` therefore makes a second, small archive (the budget's seven test binaries in the `ci-budget` profile: `ci-test` with the assertions off in `tuile-budget` and `tuile-budget-sim`, every other crate unchanged) and `budget-sim` is a job of `ci.yml` that runs it, compiling nothing; on demand it is the `budget-sim.yml` workflow, which makes that archive alone with the same action.

So a green pull request proves nothing about the Android build, the slow tests (renders included) or the budget's scenarios, digests and properties: a regression there is first seen on `main`, after the merge. A branch that touches what draws or the budget runs them on demand before it is marked ready for review, and links the runs in the pull request: `gh workflow run gpu-tests.yml --ref <branch>`, `gh workflow run budget-sim.yml --ref <branch>` (or Actions > the workflow > Run workflow, on the branch). Neither is a required check. They run on every push to `main` because a workflow nobody triggers rots unseen: `gpu-tests` was manual-only once and sat broken for days.

Release workflows, on a `vX.Y.Z` tag: `release-apps.yml` (macOS, iOS, Android) and `release-crates.yml` (crates.io, behind the `CRATES_IO_PUBLISH` variable) — `docs/releasing.md`.

No Windows CI (to be added on demand), no bench in CI (criterion locally).

## Project documentation

- Root `README.md`: what tuile is, what is in it, the crates, getting started. The disclaimer stands: 3D Tiles is an OGC Community Standard; Tuile is an independent implementation, unaffiliated with any vendor.
- Each crate: a README, included as the crate's rustdoc (`#![doc = include_str!("../README.md")]`), with doc-tested examples.
- `docs/`: the design documents; `docs/explorations/`: research notes, measurements and plans, which are not specifications.
- `site/`: the project site and the API reference, built from these documents and from rustdoc (`site/README.md`).

## Definition of "done"

A feature is done when: green tests + clean clippy + green `wasm` job + up-to-date doc + criterion checked in the roadmap. Not before.
