<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# Which crates could become sub-crates, before 1.x

A proposal. It moves nothing, changes no manifest and no code. It reads `origin/main` at
`1e0d3ec4` (v0.19.0) and the open pull requests of 2026-12-20.

**Method.** The dependency graph is `cargo metadata --no-deps --format-version 1` on that commit
(normal and dev dependencies kept apart); each crate's role is its manifest `description` and the
head of its `README.md` or `lib.rs`; the crates that are coming are read from the branches of their
pull requests. Nothing was built. Each statement is marked **(read)** when it is in a manifest, a
file or the graph, and **(deduced)** when it is a conclusion drawn from them.

**Precedent.** The scene's bindings — `tuile-scene-python`, `tuile-scene-web`, `tuile-scene-node`
— are to live under `tuile-scene` as `crates/tuile-scene/python`, `/web` and `/node`. That move is
being made in the scene's own pull requests (#621, #648, #649) and is not repeated here; it is the
pattern this document generalises.

## 1. What a sub-crate is here, and what it is not

A **sub-crate** is a crate whose directory is nested under its parent crate's directory:
`crates/<parent>/<child>/Cargo.toml`. It stays a **separate package** and a **separate workspace
member**, keeps its **name** (`tuile-film-gpu` stays `tuile-film-gpu`, only its directory becomes
`crates/tuile-film/gpu`), keeps its own version line, README, features and `publish` setting, and
is published on its own.

It is **not** a module merge (the child's code does not enter the parent's crate), **not** a
feature of the parent (nobody enables it through the parent), and **not** a rename. The child's
directory drops the parent's prefix: `tuile-budget-sim` → `crates/tuile-budget/sim`.

What nesting changes, concretely:

| Area | Today | After nesting | Cost |
|---|---|---|---|
| Workspace `members` | an explicit list of 51 paths (read: root `Cargo.toml`) | the same explicit list, with the child's new path | one line per child. Keep the list explicit: a glob such as `crates/*/*` would also match `src/`, `tests/`, `ios/`… and would need checking against cargo's handling of non-package directories (deduced) |
| Parent's published package | the crate's files, minus `exclude` (read: four crates exclude `tests/fixtures/` or `tests/frozen/`) | cargo leaves out of a package every subdirectory that holds its own `Cargo.toml` (cargo's documented packaging rule), so the child is not shipped inside the parent. Each move still proves it with `cargo package --list -p <parent>`; an explicit `exclude = ["<child>/"]` in the parent can be added if the owner wants the rule written down | none at run time; one check per move (deduced) |
| Path dependencies | `path = "../tuile-x"` everywhere (read) | the child reaches siblings with `../../tuile-x` and its parent with `..`; crates that depend on the child write `../tuile-film/gpu` | mechanical; every `version = "…"` beside a `path` is kept, so the release PR's version bump is unchanged (read: `docs/releasing.md`) |
| Relative paths inside the child's code | `#[path = "../../tuile-x/…"]`, `include_str!("../../tuile-x/…")`, `CARGO_MANIFEST_DIR` + `"../.."` (read: in `tuile-budget-sim`, `tuile-viewer-bundle`, `tuile-film-gpu`, `tuile-star-catalogue`, `tuile-terminal`) | one more `../` each, or a shorter path when the target is the parent itself | these are source lines: a move is "no behaviour change", not literally "no Rust file touched" (deduced) |
| CI | jobs name crates by package (`-p tuile-…`, nextest `binary_id(tuile-…)`), never by directory, and no workflow has a `paths:` filter (read: `.github/workflows/*.yml`, `.config/nextest.toml`) | nothing to change for the moves proposed here. The only paths in CI are `crates/tuile-viewer/android/build.sh` and `packages/tuile-viewer/build.sh`, whose crates stay where they are (read) | none |
| Release order | `cargo publish --workspace` orders by the graph (read: `docs/releasing.md`) | unchanged: the order does not depend on directories (deduced) | none |
| rustfmt, clippy, lints | one root `clippy.toml`, no per-crate `rustfmt.toml` or `clippy.toml`, `[lints] workspace = true` in 41 crates (read) | the tools look for their configuration from the crate's directory upwards, so a child finds the same root files (deduced) | none |
| IDEs | discover the workspace through `cargo metadata` | unchanged (deduced) | none |
| History | `git log -- crates/tuile-x` | a `git mv` keeps file history for `git log --follow` and for blame on the forge; `git log -- <old dir>` stops at the move | readers must use `--follow` or both paths |
| Docs and links | 270 mentions of `crates/tuile-…` paths in `docs/`, `README.md` and `site/` (read; 120 in the frozen analysis `rebalance-and-1x.md`) | links to a moved directory on `main` stop resolving; permalinks to a commit keep working. `site/scripts/rustdoc.mjs` lists crates by name (read) | update `01-architecture.md`, `README.md`, `NOTICE` and the live docs; leave dated analyses as written |
| Discoverability | `ls crates/` shows every crate | a child is found under its parent, or with `cargo metadata` | the honest cost: a reader looking for `tuile-film-gpu` must know it belongs to the film. The architecture tree must show the nesting |
| Target auto-discovery | cargo looks in `src/`, `src/bin/`, `examples/`, `tests/`, `benches/` | a child directory must not take one of those names; none of the proposed ones does, and no proposed name collides with an existing directory of its parent (read: `ls` of each parent) | none |

What nesting buys: the directory tree says which crates exist for one other crate, and a family is
moved, reviewed and deleted together. It does not enforce anything: the dependency rules are still
enforced by the manifests and CI, not by directories (deduced).

## 2. The rule

Derived from the graph, then checked against each crate's stated role.

A crate **C** is a sub-crate of **P** when all four hold:

1. **C depends on P** (a normal dependency).
2. **C adds no new branch to the graph**: every other workspace crate C depends on is already
   reachable from P. A tool whose subject is P — a simulator, a bench, a packager, an
   unpublished binary — may pull in its instruments (a terrain source, a tape, an encoder) beyond
   P's reach; its subject, read from its head comment, decides.
3. **No published crate depends on C.** Its dependents, if any, are leaves (examples, tools) or
   crates of the same family.
4. **C has no life without P**: it binds, serves, packages, simulates or benches P, read from its
   own documentation.

A crate is **never** a sub-crate, even when the four tests pass:

- **Foundations used by several siblings** (they fail test 3 anyway): `tuile-terrain` (14
  dependents), `tuile-camera` (9), `tuile-tape` (6), `tuile-pack` (6)… (read).
- **The bottom of the graph**: `tuile-budget`, `tuile-ground`, `tuile-b3dm`, `tuile-overlay`,
  `tuile-mp4`, `tuile-radiometry` (no workspace dependency) and `tuile-core`. They can be parents,
  not children. Test 1 alone fails for them; this line states it as policy (deduced).
- **Crates whose independence is a stated rule.** The core never depends on a backend (rule 1 of
  `CLAUDE.md`): the graph test alone would place `tuile-storage-foyer`, `tuile-metrics`,
  `tuile-sea`, `tuile-atmosphere`, `tuile-pack`, `tuile-terrain`, `tuile-camera` and `tuile-bing`
  under the core (each depends on the core alone, read), and nesting backends inside the core's
  directory would blur the one boundary the project insists on. The core has no children.
  The server knows nothing of USD (rule 6): `tuile-usd` and `tuile-hydra` stay apart from it.
- **Connectors** (`tuile-cesium-ion`, `tuile-bing`): their name is the one nominative exception to
  the brand rule (`docs/00-vision.md`), and they are entry points a user looks for.
- **Examples** stay in `examples/`: nothing depends on them, they are what a reader opens first, and
  `docs/releasing.md` treats the directory as a whole (not published).

The inverse shape — a crate that only its parent depends on, as an I/O-free or codec half of it
(`tuile-datasets` under `tuile-server`, `tuile-b3dm` under `tuile-core`) — is not part of the rule.
It is listed as an open question where it arises (§7).

Applied mechanically (tests 1 and 2, strictly, with no allowance for tools), the graph gives 25
crates at least one candidate parent (deduced from `cargo metadata`); tests 3 and 4, the tool
allowance and the exclusions leave the ones below.

## 3. Inventory

Columns: **Dependents** are normal dependents inside the workspace (dev-only ones in parentheses);
**Depends on** is the crate's normal workspace dependencies; names drop the `tuile-` prefix. All
three columns and **Pub.** are read from the manifests; the **Role** is the manifest's
`description`, shortened; the **Verdict** is deduced. Incoming crates are read from their branch.

### Core and the standard

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-core` | the render-agnostic 3D Tiles engine: parsing, traversal, decoding, geometry streaming | 35: atmosphere, bake, bench, bevy, bevy-viewer, bing, camera, cesium-ion, film, film-gpu, film-native, forecast-bench, globe-bulk, hydra, metrics, native-fetchers, orbit-probe, pack, pack-api, planetary, record, repository, sea, storage-foyer, tape, telemetry, terrain, tile-server, ui, usd, viewer, warm-cache, web, wgpu, wgpu-viewer (+dev: bench-run) | b3dm, budget | yes | stays top-level | the foundation; has no children by rule |
| `tuile-b3dm` | the legacy b3dm container: parse and encode | 1: core | — | yes | stays top-level | a standalone codec with no dependency; the inverse shape (§7, Q4) |
| `tuile-pnts` *(in PR #627)* | the legacy point-cloud tile: parse into typed values | core, in #628 | — | yes | stays top-level | same as b3dm |
| `tuile-ground` | the authoritative ground: a deterministic terrain contract | 0 | — | yes | stays top-level | bottom of the graph; nothing depends on it yet (§5) |

### The graphics budget

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-budget` | pure, deterministic decisions of what is loaded, uploaded, drawn, evicted | 2: budget-sim, core | — | yes | stays top-level | bottom of the graph by stated rule; becomes a parent |
| `tuile-budget-sim` | the budget's simulator: scenario catalogue, objective, parameter search | 0 | budget, camera | no | **sub-crate of `tuile-budget`** → `crates/tuile-budget/sim` | exists for the budget only; its library compiles eight files of `tuile-budget/tests/budget_sim/` through `#[path]` (read: `src/lib.rs`); camera is a scenario instrument |

### Terrain, imagery, the globe

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-terrain` | quantized-mesh decoding, geographic tiling | 14: bake, bench, bevy, cesium-ion, film, forecast-bench, globe-bulk, heightfield-serve, orbit-probe, planetary, tape, viewer, warm-cache, wgpu-viewer (+dev: bench-run, film-gpu, film-native, wgpu) | core | yes | stays top-level | shared foundation |
| `tuile-planetary` | terrain × imagery as one tile tree and loader | 10: bake, bevy, cesium-ion, film-native, globe-bulk, native-fetchers, orbit-probe, viewer, warm-cache, wgpu-viewer (+dev: wgpu) | bing, core, terrain | yes | stays top-level | shared foundation |
| `tuile-camera` | the globe camera and input controller | 9: bevy, budget-sim, forecast-bench, orbit-probe, record, tape, telemetry, ui, viewer (+dev: wgpu-viewer) | core | yes | stays top-level | shared foundation; becomes a parent |
| `tuile-forecast-bench` | validation bench of the camera's forecast | 0 | camera, core, terrain | no | **sub-crate of `tuile-camera`** → `crates/tuile-camera/forecast-bench` | benches `tuile-camera`'s predictor (`src/predict.rs`, read); terrain is an instrument |
| `tuile-catalogue` *(in PR #632)* | a catalogue of map sources as data: schema, validation, loader | datasets, server (in #642) | core | yes | stays top-level | shared by the sources stack and the datasets stack |

### Atmosphere, sky, sea, overlays, controls

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-atmosphere` | sun position, aerial perspective, sky | 9: bevy, film, film-gpu, film-native, globe-bulk, record, star-catalogue, viewer, wgpu (+dev: wgpu-viewer) | core | yes | stays top-level | shared; becomes a parent |
| `tuile-star-catalogue` | the star catalogue as Parquet and the binned table the shaders read | 0 | atmosphere | no | **sub-crate of `tuile-atmosphere`** → `crates/tuile-atmosphere/star-catalogue` | a tool run once whose output is `tuile-atmosphere/src/stars.table` (read: README, `tests/catalogue.rs`) |
| `tuile-air-calibration` *(in PR #645)* | the air's calibration: public datasets in, the air's defaults out | 0 | atmosphere | no | **sub-crate of `tuile-atmosphere`** → `crates/tuile-atmosphere/air-calibration` | writes `tuile-atmosphere/air-defaults.toml` (read: head comment); best created there in #645 |
| `tuile-sea` | a procedural sea surface: field, waves, shader | 4: film, film-gpu, viewer, wgpu | core | yes | stays top-level | shared by the renderers |
| `tuile-overlay` | geometry a host hands a renderer to draw in the world | 4: film, film-gpu, viewer, wgpu | — | yes | stays top-level | bottom of the graph, shared |
| `tuile-ui` | on-screen controls: compass, tilt, zoom, credits | 2: film-native, viewer | camera, core | yes | stays top-level | two consumers in two families |

### Scene

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-scene` *(in PR #621)* | the scene document's model: read, validated, digested, compiled | scene-web, scene-node, scene-python | atmosphere | yes | stays top-level | a parent |
| `tuile-scene-web` *(in PR #648)* | the model for JavaScript and TypeScript, as wasm | 0 | scene | no | **sub-crate of `tuile-scene`** → `crates/tuile-scene/web` | decided; being done in the scene PRs |
| `tuile-scene-node` *(in PR #648)* | the model as a Node addon | 0 | scene | no | **sub-crate of `tuile-scene`** → `crates/tuile-scene/node` | decided; being done in the scene PRs |
| `tuile-scene-python` *(in PR #649)* | the model as a Python extension | 0 | scene | no | **sub-crate of `tuile-scene`** → `crates/tuile-scene/python` | decided; being done in the scene PRs |

### Sources, transports, storage

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-cesium-ion` | connector: asset endpoints, tokens, 3D Tiles and imagery | 10: bake, catalog-proxy, film-native, globe-bulk, native-fetchers, orbit-probe, viewer, warm-cache, web, wgpu-viewer | bing, core, planetary, terrain | yes | stays top-level | connector; also depended on by two transports (§5) |
| `tuile-bing` | connector: imagery metadata, quadkeys, tiles | 8: bake, cesium-ion, globe-bulk, orbit-probe, planetary, tile-server, warm-cache, wgpu-viewer | core | yes | stays top-level | connector; also depended on by planetary and tile-server (§5) |
| `tuile-native-fetchers` | native HTTP fetchers: pooled client, disk and memory cache | 8: bake, bevy, farm, globe-bulk, orbit-probe, viewer, warm-cache, wgpu-viewer | cesium-ion, core, planetary | yes | stays top-level | a transport for every native host |
| `tuile-web` | browser transport: fetch, the protocol over postMessage | 2: bevy, viewer | cesium-ion, core | yes | stays top-level | a transport for every web host |
| `tuile-storage-foyer` | memory-over-disk content store (native) | 5: film-native, orbit-probe, pack-api, viewer, warm-cache | core | yes | stays top-level | its only parent would be the core, which has no children; merge question in §5 |
| `tuile-tile-server` | source tiles kept once: PMTiles archives per zone and layer on object storage | 4: bake, film-native, pack-api, repository (+dev: bench) | bing, core | yes | stays top-level | shared store; name question in §5 |
| `tuile-repository` | repositories over the buckets that hold packs, tapes, source tiles | 2: film-native, pack-api | core, farm, pack, radiometry, tile-server | yes | stays top-level | shared; becomes a parent |
| `tuile-pack-api` | a local, read-only HTTP API over those buckets | 0 | core, farm, repository, storage-foyer, tile-server | no | **sub-crate of `tuile-repository`** → `crates/tuile-repository/pack-api` | "the routes and what they mean are `tuile_repository::bench`'s" (read: README); a host of one library. storage-foyer is its cache |
| `tuile-farm` | a render farm's object storage: ranged reads, multipart writes, film assembly | 3: film-native, pack-api, repository | mp4, native-fetchers, pack | yes | stays top-level | three consumers |

### Server and datasets (incoming)

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-datasets` *(in PR #642)* | a dataset server's logic with no I/O, built for wasm | server | catalogue | yes | **undecided**: is it the server's I/O-free half (nest under `tuile-server`), or a library others will link (a browser, a tiler)? | the inverse shape; see Q3 |
| `tuile-server` *(in PR #642)* | the dataset server: list, describe, serve, administer | 0 | catalogue, datasets | yes | **undecided**: tests 1–4 place it under `tuile-datasets`, but it is the name the architecture announces as a product | see Q3 |

### Rendering, viewer, hosts

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-wgpu` | the reference wgpu backend (native + wasm) | 4: bevy, globe-bulk, orbit-probe, viewer (+dev: bench-run, record) | atmosphere, core, overlay, sea | yes | stays top-level | shared by every interactive host |
| `tuile-bevy` | the globe inside a Bevy application, on the host's device | 1: bevy-viewer | atmosphere, camera, core, metrics, native-fetchers, planetary, telemetry, terrain, web, wgpu | yes | stays top-level | a host of its own that composes the globe (ten crates), not an adapter of one; fails test 2 |
| `tuile-viewer` | the interactive viewer as a library | 3: bench-run, terminal, wgpu-viewer | atmosphere, camera, cesium-ion, core, metrics, native-fetchers, overlay, planetary, sea, storage-foyer, tape, telemetry, terrain, ui, web, wgpu | no | stays top-level | an application library; becomes a parent (it already holds `ios/`, `android/`, `macos/`) |
| `tuile-viewer-bundle` | packages the viewer as a macOS bundle, draws its icon | 0 | — | no | **sub-crate of `tuile-viewer`** → `crates/tuile-viewer/bundle` | no Rust dependency on the viewer, but reads its files in ten places through `include_str!` and its shells call it with `-p tuile-viewer-bundle` (read); test 1 is met by its files, not its manifest |
| `tuile-terminal` | the globe in a terminal: the viewer off screen, frames as pixels or cells | 0 (+dev: wgpu-viewer) | viewer | no | **sub-crate of `tuile-viewer`** → `crates/tuile-viewer/terminal` | a front end of the viewer alone |
| `tuile-metrics` | the core's counters through the metrics facade and a Prometheus endpoint | 4: bake, bevy, telemetry, viewer (+dev: wgpu-viewer) | core | yes | stays top-level | shared |
| `tuile-telemetry` | a viewer's numbers to a collector: OTLP metrics, CPU profiles | 2: bevy, viewer (+dev: wgpu-viewer) | camera, core, metrics | yes | stays top-level | two hosts |

### Film, bake, packs

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-pack` | the pre-baked scene container | 6: bake, farm, film, film-native, hydra, repository | core | yes | stays top-level | shared format |
| `tuile-bake` | bakes a frame range into a pack | 2: film-native, hydra | bing, cesium-ion, core, film, metrics, native-fetchers, pack, planetary, tape, terrain, tile-server | yes | stays top-level | a pipeline stage with two consumers |
| `tuile-film` | a pre-baked film read frame by frame, no GPU, no I/O | 3: bake, film-gpu, film-native (+dev: pack-api) | atmosphere, core, overlay, pack, sea, terrain | yes | stays top-level | shared; becomes a parent |
| `tuile-film-gpu` | renders a pre-baked film on wgpu | 1: film-native | atmosphere, core, film, overlay, sea | yes | **sub-crate of `tuile-film`** → `crates/tuile-film/gpu` | the GPU backend of the film reader; adds no branch (every dependency is already the film's); its one dependent is the film family |
| `tuile-film-native` | renders a film natively from packs and the tile store | 2: bench-run, record | atmosphere, bake, cesium-ion, core, farm, film, film-gpu, mp4, pack, planetary, radiometry, repository, storage-foyer, tape, tile-server, ui | yes | stays top-level | composes sixteen crates; fails test 2 |
| `tuile-radiometry` | radiometric harmonisation of imagery tiles | 2: film-native, repository (+dev: pack-api) | — | yes | stays top-level | bottom of the graph |
| `tuile-mp4` | H.264 samples into an mp4, in memory | 3: bench-run, farm, film-native | — | yes | stays top-level | bottom of the graph, shared |
| `tuile-tape` | record a camera path and fly it again, in MCAP | 6: bake, bench, film-native, record, usd, viewer (+dev: bench-run, film-gpu, wgpu, wgpu-viewer) | camera, core, terrain | yes | stays top-level | shared |
| `tuile-record` | a recorded viewer session as an mp4 and a Parquet sidecar | 0 | atmosphere, camera, core, film-native, tape | no | **undecided**: a tool of the tape (it reads `tuile_tape::session`), of the viewer (which records the sessions), or of the bench family? | see Q5 |

### USD and Hydra

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-usd` | the manifest stage: a camera path and a Globe prim, as `.usda` text | 0 | core, tape | yes | stays top-level | a standalone library and CLI by rule 6; its graph parent (tape) is not its subject |
| `tuile-hydra` | C ABI over the geometry server, for an OpenUSD/Hydra plugin | 0 | bake, core, pack | no | stays top-level | a façade over three crates; the graph names bake as a parent, which is not its subject |

### The flight bench

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-bench` | the flight bench's tools: scenario file → tape over a terrain | 0 | core, tape, terrain (+dev: tile-server) | no | stays top-level | the bench family's parent |
| `tuile-bench-run` | the bench's run: headless viewer frames encoded into the run's film | 0 | film-native, mp4, viewer (+dev: core, tape, terrain, wgpu) | no | **sub-crate of `tuile-bench`, once PR #652 lands** → `crates/tuile-bench/run` | on `main` it does not depend on `tuile-bench`; #652 adds that dependency (read: its diff). Before it, test 1 fails |

### Examples (workspace members under `examples/`)

| Crate | Role | Dependents | Depends on | Pub. | Verdict | Reason |
|---|---|---|---|---|---|---|
| `tuile-wgpu-viewer` | the viewer application over the public connectors | 0 | bing, cesium-ion, core, native-fetchers, planetary, terrain, viewer | no | **undecided**: it is the package the macOS release builds (read: `scripts/release/macos.sh`, `package=tuile-wgpu-viewer`), not an example | see Q6 |
| `tuile-bevy-viewer` | a Bevy application showing the globe | 0 | bevy, core | no | stays in `examples/` | an example |
| `tuile-catalog-proxy` | the tile catalog behind a proxy that holds its token | 0 | cesium-ion | no | stays in `examples/` | an example; the web page and the APK use it (read: `01-architecture.md`) |
| `tuile-heightfield-serve` | a synthetic relief served as quantized-mesh and XYZ imagery | 0 | terrain | no | stays in `examples/` | an example |
| `tuile-globe-bulk` | bulk multi-tile globe renders to PNG | 0 | atmosphere, bing, cesium-ion, core, native-fetchers, planetary, terrain, wgpu | no | stays in `examples/` | a harness |
| `tuile-orbit-probe` | headless orbit that measures tile churn | 0 | bing, camera, cesium-ion, core, native-fetchers, planetary, storage-foyer, terrain, wgpu | no | stays in `examples/` | a harness |
| `tuile-warm-cache` | fills the tile store with the coarse pyramid | 0 | bing, cesium-ion, core, native-fetchers, planetary, storage-foyer, terrain | no | stays in `examples/` | a harness |
| `tuile-decode-bench` | PNG decoding compared between two decoders | 0 | — | no | stays in `examples/` | no tuile dependency; see §5 |

`examples/web-viewer` and `examples/web-viewer-vite` are pages, not cargo packages; `packages/`
holds npm and Python packages, not crates (read). Neither is in scope.

### Count

| Verdict | On `main` (51 members) | Incoming (9) | Total |
|---|---|---|---|
| stays top-level (or in `examples/`) | 41 | 3 (`tuile-scene`, `tuile-pnts`, `tuile-catalogue`) | 44 |
| sub-crate | 8 (`budget-sim`, `forecast-bench`, `star-catalogue`, `pack-api`, `viewer-bundle`, `terminal`, `film-gpu`, `bench-run` after #652) | 4 (`air-calibration`, the three scene bindings) | 12 |
| could be merged as a module | 0 | 0 | 0 |
| undecided | 2 (`record`, `wgpu-viewer`) | 2 (`datasets`, `server`) | 4 |

Of the 41 that stay on `main`, 7 are examples.

## 4. The proposed tree

```text
crates/
│   — the standard and the bottom of the graph
├── tuile-core/
├── tuile-b3dm/
├── tuile-pnts/                    (PR #627)
├── tuile-ground/
├── tuile-budget/
│   └── sim/                       tuile-budget-sim
│   — the globe
├── tuile-terrain/
├── tuile-planetary/
├── tuile-camera/
│   └── forecast-bench/            tuile-forecast-bench
├── tuile-catalogue/               (PR #632)
├── tuile-atmosphere/
│   ├── star-catalogue/            tuile-star-catalogue
│   └── air-calibration/           tuile-air-calibration (PR #645)
├── tuile-sea/
├── tuile-overlay/
├── tuile-ui/
├── tuile-scene/                   (PR #621)
│   ├── web/                       tuile-scene-web
│   ├── node/                      tuile-scene-node
│   └── python/                    tuile-scene-python
│   — sources, transports, storage, serving
├── tuile-cesium-ion/
├── tuile-bing/
├── tuile-native-fetchers/
├── tuile-web/
├── tuile-storage-foyer/
├── tuile-tile-server/
├── tuile-farm/
├── tuile-repository/
│   └── pack-api/                  tuile-pack-api
├── tuile-datasets/                (PR #642; nesting undecided, Q3)
├── tuile-server/                  (PR #642)
│   — rendering and hosts
├── tuile-wgpu/
├── tuile-bevy/
├── tuile-viewer/
│   ├── android/  ios/  macos/     (already there: the shells, not crates)
│   ├── bundle/                    tuile-viewer-bundle
│   └── terminal/                  tuile-terminal
├── tuile-metrics/
├── tuile-telemetry/
│   — films
├── tuile-pack/
├── tuile-bake/
├── tuile-film/
│   └── gpu/                       tuile-film-gpu
├── tuile-film-native/
├── tuile-radiometry/
├── tuile-mp4/
├── tuile-tape/
├── tuile-record/                  (placement undecided, Q5)
│   — USD
├── tuile-usd/
├── tuile-hydra/
│   — the flight bench
└── tuile-bench/
    └── run/                       tuile-bench-run (after PR #652)
```

`crates/` goes from 43 entries to 35 on `main` (40 once the five incoming top-level crates land,
against 52 without nesting) (deduced). Families are comments here only: directories are crates, never
family folders, because a family folder would be a directory that is not a crate.

## 5. Adjacent questions for 1.x (listed, not designed)

**Mergeable or splittable.**
- `tuile-film-gpu` into `tuile-film` behind a `gpu` feature was proposed in
  `rebalance-and-1x.md` §7.1. This document prefers the sub-crate: `tuile-film` says "no GPU, no
  I/O" (read), and a package boundary keeps that true by construction where a feature does not
  (deduced).
- `tuile-native-fetchers` + `tuile-storage-foyer` into one native platform crate, and
  `tuile-terrain` + `tuile-planetary` into one globe crate, were also proposed there (§7.1); still
  open.
- `tuile-terminal` is small and depends on the viewer alone: a `terminal` feature of the viewer
  would also do (deduced). The sub-crate is proposed because it keeps the viewer's dependency set
  unchanged.
- `tuile-tile-server` was proposed for a split into its storage API and internal tiers
  (`rebalance-and-1x.md` §7.1); still open.

**Layering that the layout makes visible.**
- Two generic transports depend on a connector: `tuile-native-fetchers` and `tuile-web` implement
  `tuile_cesium_ion::IonHttp` (read: `src/lib.rs:20`, `src/transport.rs:14`). The connector could
  take a generic HTTP seam from the core instead, so transports know no connector (deduced).
- Two generic crates depend on a connector: `tuile-planetary` and `tuile-tile-server` call
  `tuile_bing::is_empty_tile`, `is_known_empty_tile`, `is_empty_digest`, `is_placeholder` (read).
  The connector could hand these in as a source's empty-tile policy (deduced).

**Names that do not fit their family.**
- `tuile-tile-server` is a store ("source tiles kept once… on object storage", read), not a
  server, and `tuile-server` is coming beside it as the dataset server.
- `tuile-star-catalogue` and `tuile-catalogue` (incoming) share a word and nothing else; nesting
  the first under the atmosphere helps the tree, not the name.
- `bench` names three unrelated things: the flight bench (`tuile-bench`, `tuile-bench-run`), the
  camera forecast's bench (`tuile-forecast-bench`) and a PNG decoder comparison
  (`tuile-decode-bench`). `tuile-pack-api`'s README calls its API "the bench's API" (read).
- `tuile-wgpu-viewer` is the shipped application, not a wgpu example (Q6).

**`publish = false` against `docs/releasing.md`.**
- Unpublished on `main` but not listed in the release doc's "Not published" table:
  `tuile-bench`, `tuile-bench-run`, `tuile-budget-sim`, `tuile-forecast-bench`, `tuile-terminal`
  (read). The table lists the other six (`viewer`, `viewer-bundle`, `record`, `star-catalogue`,
  `hydra`, `pack-api`) correctly.
- Published but missing from the release doc's topological order: `tuile-budget` (which the core
  depends on), `tuile-ground`, `tuile-sea` (read).
- The incoming crates set it as follows (read): `tuile-scene-web`, `-node`, `-python` and
  `tuile-air-calibration` unpublished; `tuile-scene`, `tuile-pnts`, `tuile-catalogue`,
  `tuile-datasets`, `tuile-server` published. #627, #632, #642 and #649 touch the release doc, the
  architecture doc or the README in their own diff (read).

**Nothing depends on it, nothing ships it.**
- `tuile-ground`: published, no workspace dependent (read). A contract for simulations; fine, but
  nothing in the workspace exercises it beyond its own tests.
- `tuile-decode-bench` (`examples/decode-bench`): no tuile dependency, a near copy of
  `lab/pmtiles-compression/decode-bench` (read: `diff -rq`). It belongs to `lab/`, which is outside
  the workspace.
- `tuile-forecast-bench`: a binary of record for an exploration note (read: its head comment);
  no CI job runs its binary (read: no `-p tuile-forecast-bench` in the workflows).

**Third-party names outside connector crates.** The rule (`docs/00-vision.md`): no third-party
brand in crate names, except connectors. Crate names that carry another project's name without
being connectors (read): `tuile-bevy` (a game engine it hosts in), `tuile-hydra` (the renderer
framework it plugs into), `tuile-storage-foyer` (the caching library it wraps), `tuile-wgpu` (the
graphics library it renders with). `tuile-usd` and `tuile-mp4` name formats, closer to standards.
Either the rule's exception is widened to "integration crates name what they integrate", or these
are renamed before 1.x; the owner's call (Q7).

## 6. Migration plan

**Order.** Leaves first, one family per pull request, each a pure `git mv` plus manifests, root
`members`, the relative path literals listed in §1, and the docs that name the paths. No behaviour
change, no rename.

| # | Pull request | Moves | Open PRs touching the moved directories (read) | Rebase cost for others (deduced) |
|---|---|---|---|---|
| 1 | budget | `tuile-budget-sim` → `tuile-budget/sim` | none | none: #476, #548, #564, #628 edit `crates/tuile-budget/` files, which do not move |
| 2 | camera | `tuile-forecast-bench` → `tuile-camera/forecast-bench` | none | none |
| 3 | repository | `tuile-pack-api` → `tuile-repository/pack-api` | none | none |
| 4 | viewer | `tuile-viewer-bundle` → `tuile-viewer/bundle`, `tuile-terminal` → `tuile-viewer/terminal` (+ `tuile-wgpu-viewer` if Q6 says yes) | none for bundle and terminal; #553 edits `examples/wgpu-viewer` | none for #629, #640, #553 on the viewer itself; #553 only if Q6 moves the app |
| 5 | atmosphere | `tuile-star-catalogue` → `tuile-atmosphere/star-catalogue` | none | none for #620, #644 (they edit atmosphere files that stay). `tuile-air-calibration` is best created at its nested path inside #645 itself, as the scene bindings are |
| 6 | bench | `tuile-bench-run` → `tuile-bench/run` | #652 | after #652 merges; doing it before would force #652 to rebase and would nest a crate that does not yet depend on its parent |
| 7 | film | `tuile-film-gpu` → `tuile-film/gpu` | #548, #561, #620, #628, #645 | the costliest: five PRs in three stacks (#620 → #644 → #645; #627 → #628 → #629) and two singles (#548, #561). git's rename detection carries most edits to the new paths; new files they add under the old directory and the `path = "../tuile-film-gpu"` lines conflict. Pick a moment when those have merged or are parked |

Every move also edits the root `members` list, which the seven crate-adding PRs edit too (#621,
#627, #632, #642, #645, #648, #649, read): a one-line conflict each, resolved by keeping both
lines. Moves 1–5 can go in any order; 6 waits for #652; 7 waits for the film stacks. The scene
bindings are not in this table: their nesting happens inside #621, #648 and #649.

**What each move must prove**, in its pull request:
- the workspace's checks are green on the rebased head (the usual CI; nothing in it names a
  directory that moves, read);
- `cargo package --list -p <parent>` lists no file of the child (for published parents:
  `tuile-budget`, `tuile-camera`, `tuile-repository`, `tuile-atmosphere`, `tuile-film`); for an
  unpublished parent (`tuile-viewer`, `tuile-bench`) the list is shown anyway;
- the release dry run (`release-crates.yml` on `workflow_dispatch`) gives the same order as before
  (it fails today at packaging on the git dependencies listed in `docs/releasing.md`; the proof is
  that it fails at the same place);
- the `wasm` job's package list names packages, not paths (read): unchanged unless a crate is
  renamed, which none is. `tuile-film-gpu` stays in it under its name;
- for the film move, the slow GPU tests (`gpu-tests.yml`) on the branch, since `tuile-film-gpu`'s
  tests write to `CARGO_MANIFEST_DIR/../../target/test-renders` (read), a path the move changes.

**What breaks downstream.**
- Crate names are unchanged, so dependents by name, crates.io names and `docs.rs/<crate>` URLs are
  unchanged (deduced). No tuile crate is on crates.io yet: `docs/releasing.md` says
  `cargo publish --workspace` fails at packaging until the git dependencies are cleared (read).
- `repository` and `homepage` are inherited from the workspace and point to the repository root,
  not to a crate directory; `readme` is each crate's own `README.md`, found by cargo in the
  package's directory, so it moves with it (read: root `Cargo.toml`, deduced for `readme`).
- A git dependency (`tuile-x = { git = "…" }`) finds a package by name anywhere in the repository,
  so it keeps working (cargo's behaviour, deduced).
- What does break: a downstream `path = "…/crates/tuile-film-gpu"` into a local checkout, and links
  to a moved directory on `main` (permalinks to a commit keep working).

## 7. Open questions for the owner

1. **Adopt the rule of §2 as a written convention?** Recommendation: yes, as a short paragraph in
   `docs/20-conventions.md` and the tree in `docs/01-architecture.md`, so a new crate is placed by
   the rule rather than case by case.
2. **Move `tuile-film-gpu` now or after the film stacks?** Recommendation: last, once #620 → #644
   → #645 and #627 → #628 → #629 have merged; it is the one move that costs other PRs a real
   rebase.
3. **Datasets and server: which way, if any?** The graph places `tuile-server` under
   `tuile-datasets`; the architecture names `tuile-server` as the product. Recommendation: keep
   both top-level until the stack #642 → #643 → #646 has merged and the server's other pieces are
   known; if `tuile-datasets` then has no dependent but the server, nest it as
   `crates/tuile-server/datasets` (the inverse shape, written into the rule as its one allowed
   form: an I/O-free half that exists so its parent's decisions build for wasm).
4. **The legacy codecs (`tuile-b3dm`, `tuile-pnts`, any later i3dm/cmpt): under the core or
   top-level?** Recommendation: top-level. They have no dependency, are the only crates publishable
   today, and a tiler can use them without the engine; nesting them under the core would suggest
   they are the core's internals.
5. **`tuile-record`: where?** Recommendation: leave it top-level for now. It reads the tape's
   session format and encodes through `tuile-film-native`; neither parent passes test 2 cleanly. If
   it ends up as the bench's instrument (it and `tuile-bench-run` both turn viewer frames into an
   mp4 with measures), nest it under `tuile-bench`.
6. **`tuile-wgpu-viewer`: an example or the application?** It is what the macOS release builds.
   Recommendation: move it to `crates/tuile-viewer/app` with the viewer family (move 4), and decide
   separately whether its name should change; this document keeps names unchanged.
7. **Third-party names outside connectors** (`tuile-bevy`, `tuile-hydra`, `tuile-storage-foyer`,
   `tuile-wgpu`). Recommendation: widen the written exception to integration crates that name the
   project they integrate with, rather than rename crates whose name is their purpose; settle it
   before 1.x either way, since a rename after publishing is a new crate.
8. **An explicit `exclude` in each parent?** Recommendation: no; cargo already leaves nested
   packages out, and the `cargo package --list` check of each move proves it. Add it only if a
   parent ever sets `include`, which would override the default.

## What this document does not cover

- No crate was built; the counts and paths are from `cargo metadata` and the files on
  `1e0d3ec4`. The file lists of open pull requests come from the forge's API, which caps a pull
  request's files at 100; a large PR could touch a moved directory without appearing above.
- The scene bindings' move is recorded, not designed; its details are in #621, #648, #649.
- Merges, splits and renames are listed in §5, not designed.
- `packages/`, `integrations/` and `lab/` are not crates of the workspace and are left as they are.
