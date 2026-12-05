# 23 — The flight bench

The flight bench flies a scripted path through the **interactive** viewer, records
every frame it draws, and finds every anomaly in every frame. Runs are kept by
scenario and by engine version, so the same path can be compared from one version
to the next.

| Part | Status |
|---|---|
| Waypoints at a height above the ground (`agl=`) | **In review** (#494) |
| Everything else in this document | **Specified here**, not started |

Every field of the data contract below is marked **exists today** (with its file
and line) or **to be written** (with the lot that writes it, §7). A lot codes to
this document. A change to the contract is made in this document, in the same
pull request as the code.

## 1. Purpose, and what it is not

The bench measures what a person sees while the camera moves: ground missing or
too coarse, imagery arriving late, flicker, textures and vertices that visibly
change. It brings those numbers down release after release, in this order:

1. holes;
2. download delay;
3. flicker;
4. textures that visibly move or change;
5. vertices that visibly change.

Its centre of attention is the display cycle of every mesh and every drape:
wanted, requested, fetched, decoded, uploaded, first drawn, replaced, evicted.

It is:

- **The interactive path.** It uses the session, the graphics budget, the
  fetchers, the uploads and the renderer that a window uses. It runs on the
  wall clock: the camera is wherever the path is at that wall instant, loads
  land when the network delivers them, and nothing waits for the picture to
  converge.
- **An instrument on the real render system.** Every number comes from an
  observer of the real render system (`BudgetObserver`, the headless
  `Observer`) or from targets written by the real render pass. Nothing renders
  in a way of its own to be measured.

It is not:

- **The film path.** `tuile-film-*` renders offline: each frame waits for its
  tiles. The bench measures what the interactive viewer did not wait for.
- **A device benchmark.** A run measures the engine on the bench's GPU class.
  Two runs compare only on the same class (§6), and the manifest names it.
- **A test against anything in production.** A run reads only the frozen
  corridor of §3.1, served by its own process.

## 2. Architecture

```text
scenario.toml ──composer──▶ tape.mcap ─┐
corridor archives ──────────────────────┤
                                        ▼
                     runner (GPU batch job, one task)
   stage the corridor in memory ─▶ shaped loopback server ─▶ headless viewer, Pace::Wall
                                                              │ readback buffer (never waits)
                         ┌────────────────────┬───────────────┼──────────────┐
                    frames.mp4           aux.mcap        session.mcap     validity
                         └──────── checker (bounded streams) ─┘
                      lifecycle.parquet · anomalies.parquet · summary.json
                                        ▼
                      object-store bucket ◀── edge worker behind an access policy ── page
                                        ▲
                                 notebooks (lab/bench)
```

| Part | Lives in | What exists today |
|---|---|---|
| Scenario composer: a scenario file becomes a tape | `tuile-bench` (new tool crate) | Waypoint paths (`crates/tuile-tape/src/waypoints.rs`). `agl=` waypoints and `WaypointPath::plan_over(&dyn Ground, &Follow)` in #494. Zoom and orbit generators exist only as subcommands of the `tuile-tape` binary (`crates/tuile-tape/src/bin/tuile-tape/zoom.rs`, `orbit.rs`). `tuile-tape` takes the ground it is handed and gains no dependency. |
| Wall-clock playback | `tuile-tape` (the tape's wall frame period, sampling by instant); `tuile-viewer` (`Pace` on the app and the headless entry) | Playback is frame-locked: one pose per drawn frame (`crates/tuile-viewer/src/app/tape.rs:124`, `Headless::fly` at `crates/tuile-viewer/src/control/mod.rs:758`). |
| Runner | beside the headless runner, `examples/wgpu-viewer` | `Headless` (`crates/tuile-viewer/src/control/mod.rs`). Its `step` (`:543`) runs on the wall's refresh, but its picture read blocks on the GPU every frame (`crates/tuile-viewer/src/app/offscreen.rs:135`). |
| Capture | `tuile-viewer` (readback buffer, aux targets); `tuile-film-native` (encoder) | `tuile_wgpu::ReadbackRing` (`crates/tuile-wgpu/src/readback.rs:140`) never waits and counts drops. A window's recording uses it (`crates/tuile-viewer/src/recording.rs:112`, `PictureSettings`: 30 fps, half scale, JPEG, `:134`). The film's hardware encode loop (`crates/tuile-film-native/src/encode.rs`, `nvenc.rs`). |
| Lifecycle topics | `tuile-budget` (records), `tuile-viewer` (tape sink), the fetchers (`/fetch/*`) | `BudgetObserver` (`crates/tuile-budget/src/observe.rs:167`), wired only in tests. `StepRecord` (`:93`), `FrameRecord` (`:134`), `BudgetEvent` (`:47`). Only `/budget/step` is on a tape, as aggregates (`crates/tuile-viewer/src/control/log.rs:153`). The planned topics are in `docs/explorations/graphics-budget-to-be-and-spec.md` (the MCAP session tape, §16). |
| Corridor and shaped server | `tuile-bench` (bake); the runner (serve) | `tuile_terrain::Grid` and `HeightfieldSource` serve quantized-mesh terrain from a grid (`examples/heightfield-serve`). The viewer takes sources by address (`--terrain-url`, `--imagery-template`: `crates/tuile-viewer/src/start.rs:521`). |
| Checker | `tuile-bench` | `tuile-record` writes a Parquet row per frame (`crates/tuile-record/src/lib.rs:27`) and diagnoses luma flicker and black ground (`diagnose.rs`). `tuile_tape::scan::bare_ground` (`crates/tuile-tape/src/scan.rs:52`). |
| Bucket, job, image build, CI launch | `integrations/bench/` | The film's GPU batch jobs (`integrations/film/infra`, `docs/22-film-jobs.md`) and their launcher (`tuile-launch-job`, `crates/tuile-farm`). |
| Comparison page | `integrations/bench/` (edge worker and static page) | Nothing. |
| Notebooks | `lab/bench` (typed package, strict typing, `# %%` notebooks paired by role, as `lab/overzoom`) | Nothing. |

## 3. The data contract

### 3.1 Sources and the corridor

A run reads **open data only**, frozen into archives that its own process
serves. It never reads a live tile service or a derived layer served by an API.

| Role | Source | Licence | Attribution shown |
|---|---|---|---|
| Terrain, every level | Copernicus DEM GLO-30, baked to quantized-mesh by `tuile_terrain::HeightfieldSource` | Copernicus DEM licence (free use and redistribution, with attribution) | "Copernicus DEM © DLR e.V. 2010–2014 and © Airbus Defence and Space GmbH 2014–2018, provided under COPERNICUS by the European Union and ESA" |
| Imagery, French side | IGN BD ORTHO | Licence Ouverte Etalab 2.0 | "© IGN – BD ORTHO, Etalab 2.0" |
| Imagery, Spanish side | PNOA orthophotography (IGN Spain / CNIG) | CC BY 4.0 | "PNOA cedido por © Instituto Geográfico Nacional" |
| Imagery, coarse levels of the corridor | our own pyramid, averaged from the two above | as its sources | as its sources |
| Imagery, outside the corridor | NASA Blue Marble | public domain | "NASA Earth Observatory" |

A corridor is one directory of the bucket (§3.2):

- `corridor.toml`:
  - `name`;
  - a `[bounds]` table (degrees: `west`, `south`, `east`, `north`);
  - per layer: `role` (`terrain` or `imagery`), `source`, `licence`,
    `attribution`, `min_level`, `max_level` (30 at most), `archive` (key),
    `sha256`, and optionally its own `bounds` as an inline table (the
    corridor's when left out). A layer's name is its archive's file stem: lower
    case letters, digits and `-`, unique in the corridor.
  - at least one terrain layer and one imagery layer.
- One archive per layer, PMTiles, tiles stored as they are served (no tile
  compression; the header says so and is checked at opening):
  - terrain tiles as quantized-mesh with the `octvertexnormals` extension, on
    the geographic grid, stored one level down as the tile server's own
    archives are;
  - imagery as JPEG on the web-mercator grid.

The corridor's digest is the first 16 hex digits of the SHA-256 of the raw
bytes of its `corridor.toml`, which names the archives by digest. A corridor is
opened only from a directory whose last two components are its name and that
digest, and each archive's SHA-256 is verified once, on the bytes that are
staged in memory and served. A scenario is refused against a corridor whose
name or digest is not the one it states. The format and the server are written
(L6); the bake that makes a corridor from public sources is to be written.

**What the server serves**, on 127.0.0.1 only:

| Route | Answer |
|---|---|
| `GET /terrain/layer.json` | derived from `corridor.toml`: the union of what the terrain layers declare, per level |
| `GET /terrain/{z}/{x}/{y}.terrain` | quantized-mesh, TMS rows |
| `GET /imagery/{z}/{x}/{y}.jpg` | JPEG, web-mercator rows |

**Coverage is declared, in bands.** A layer covers its levels over its bounds,
taken tile-aligned. A role has several layers: the corridor at fine levels, a
wider region at middle levels, the globe at coarse levels. That is what serves
the far field and a zoom-out.

- The server gives each role one route. The role's layers are tried in the
  file's order, and the first that declares the tile and holds it answers. The
  file's order is the precedence, finest first.
- Terrain's `layer.json` advertises the union of what the terrain layers
  declare, so the viewer does not ask for terrain outside it.
- A served tile is always whole. Sources that share a tile are composited per
  pixel by the bake, never by the server, and a tile that straddles a layer's
  bounds is baked whole. No half-empty tile is served.

**Three kinds of miss**, counted apart, each with its first few keys:

| Miss | Answer | Consequence |
|---|---|---|
| a tile inside a layer's declared coverage that no archive holds | 404 | the corridor is defective: the run is invalid (`corridor_incomplete`) |
| a tile outside every declared coverage | 404, as the viewer expects an absence | logged with `outside: true` and counted in the manifest (`counts.requests_outside_coverage`); not invalid by itself |
| an unknown route, or a method other than GET | 404 or 405 | the run is invalid (`source_outside_corridor`) |

**The server's request log.** The server writes one record per request into
`session.mcap`, topic `/server/requests` (`tuile.ServerRequest`), on the run's
wall clock. It is the only place the wire is observed, and it costs the viewer
nothing: a record is handed over without a wait, from wherever the answer ends.

| Field | Meaning |
|---|---|
| `route` | `terrain`, `imagery`, `layer.json` or `unknown` |
| `layer` | the layer that answered; null on a miss and on `layer.json` |
| `level`, `x`, `y` | as the viewer asked them (the terrain's row for terrain, the web-mercator row for imagery); null on `layer.json` and on an unknown route |
| `status` | the HTTP status |
| `outside`, `incomplete`, `unknown_route` | which kind of miss, if any (above) |
| `arrived_us` | when the request arrived |
| `first_byte_us`, `last_byte_us` | when the answer's first and last bytes were handed to the connection; equal for an empty answer; null when nothing was sent |
| `bytes` | the body's size |
| `bytes_sent` | what was handed to the connection: less than `bytes` when the client closed first, a cancelled load. It can exceed what the client read by the socket's buffer, so a close near the end of a small body reads as sent; the checker joins a cancel with `/fetch/cancels` |
| `latency_us` | the latency drawn for this request (§6), keyed by the seed, the route, the tile and how many times that tile has been asked: the same on every run of one build |
| `queue_wait_us` | what it waited for one of the profile's requests in flight |
| `link_wait_us` | what it waited for the link |

An imagery request serves every drape whose footprint it overlaps at that
level; attributing it is the checker's work. A request the profile loses is
answered 503 and logged like any other.

### 3.2 The bucket layout

One bucket of its own, holding nothing else. Keys:

```text
corridors/<corridor>/<corridor-digest>/corridor.toml
corridors/<corridor>/<corridor-digest>/<layer>.pmtiles
scenarios/<scenario>/<scenario-digest>/scenario.toml
scenarios/<scenario>/<scenario-digest>/tape.mcap
scenarios/<scenario>/<scenario-digest>/flight.parquet
runs/<scenario>/<scenario-digest>/<engine-version>/<run-id>/manifest.json
runs/<scenario>/<scenario-digest>/<engine-version>/<run-id>/session.mcap
runs/<scenario>/<scenario-digest>/<engine-version>/<run-id>/aux.mcap
runs/<scenario>/<scenario-digest>/<engine-version>/<run-id>/frames.mp4
runs/<scenario>/<scenario-digest>/<engine-version>/<run-id>/lifecycle.parquet
runs/<scenario>/<scenario-digest>/<engine-version>/<run-id>/anomalies.parquet
runs/<scenario>/<scenario-digest>/<engine-version>/<run-id>/summary.json
runs/<scenario>/<scenario-digest>/<engine-version>/<run-id>/timeline.json
```

**Identifiers**

- `<scenario>` and `<corridor>`: lower-case ASCII, digits and `-`.
- Digests: the first 16 hex digits of the SHA-256 defined in §3.1 and §3.8.
- `<engine-version>`: `v<workspace version>-<first 12 hex digits of the
  commit>`, for example `v0.19.0-3615d44c0a1b`. A run of a tree with
  uncommitted changes is refused.
- `<run-id>`: `<start, UTC, YYYYMMDDTHHMMSSZ>-r<repetition>-<6 random hex digits>`.
  It sorts by start.

The scenario digest is part of the key because a changed scenario is a
different flight: its runs do not compare with the old ones.

**Writing and listing**

- A run's directory is written once, by its job.
- `manifest.json` is written **last**: a directory without one is an
  unfinished run, and every reader ignores it.
- Nothing is overwritten.
- There is no index file. Readers list by prefix with `/` as delimiter. This
  avoids races between parallel runs.
- A reader that cannot list the bucket itself (the comparison page) reads the
  store through two requests, answered alike by the page's development
  server, from a directory, and by the worker in front of the bucket:
  - `GET <store>/_list?prefix=<key prefix>` returns
    `{ "prefix", "prefixes": [...], "objects": [{ "key", "size" }] }`: one
    level under the prefix, `/` as delimiter;
  - `GET <store>/<key>` returns the object and honours `Range`.

  Both are read-only. There is no other route into the store.

All to be written (L11).

### 3.3 `manifest.json`

One JSON object. To be written (L9), except where marked.

| Field | Type | Meaning |
|---|---|---|
| `schema` | integer | `1`; bumped on any incompatible change |
| `scenario.name`, `scenario.digest` | string | as in the key |
| `corridor.name`, `corridor.digest` | string | the corridor flown |
| `engine.version` | string | `<engine-version>` |
| `engine.commit` | string | the full commit hash |
| `engine.image` | string | the content digest of the image that ran |
| `run.id` | string | `<run-id>` |
| `run.repetition` | integer | 1, 2 or 3 |
| `run.started_utc`, `run.ended_utc` | string | RFC 3339, UTC |
| `host.gpu` | string | the adapter's name as the graphics API reports it |
| `host.driver` | string | the driver's name and version |
| `host.backend` | string | the graphics backend |
| `host.cpus` | integer | logical CPUs given to the task |
| `host.memory_bytes` | integer | memory given to the task |
| `render.viewport` | [integer, integer] | pixels drawn, width and height |
| `render.refresh_hz` | number | the refresh the headless run steps at (`Start::refresh_hz`, exists today) |
| `render.pace` | string | `"wall"` |
| `render.wall_period_s` | number | the tape's wall frame period (§3.8) |
| `render.scene_instant_utc` | string | the scene instant the run is lit at; the scene clock's rate is 0 |
| `capture.codec` | string | `"h264"` |
| `capture.qp` | integer | the constant quantiser |
| `capture.gop` | integer | frames between key frames |
| `capture.b_frames` | integer | always `0`, so sample *n* of the mp4 is drawn frame *n* |
| `capture.readback_slots` | integer | the readback buffer's depth, as derived (§4) |
| `capture.aux_divisor` | integer | the aux planes' pixel = `aux_divisor × aux_divisor` frame pixels |
| `capture.depth_steps_per_octave` | integer | the depth plane's quantisation (§3.5) |
| `network.profile` | string | its name |
| `network.digest` | string | SHA-256 (16 hex) of its canonical TOML |
| `network.seed` | integer | the shaping RNG's seed |
| `sources` | array | one object per layer: `role`, `source`, `licence`, `attribution`, `archive`, `sha256` |
| `counts.frames_drawn` | integer | frames the render loop drew |
| `counts.frames_captured` | integer | frames encoded into `frames.mp4` |
| `counts.aux_frames` | integer | frames with all aux planes |
| `counts.frames_refused`, `counts.frames_lost` | integer | frames refused at the buffer's bound, and frames handed over and not delivered |
| `counts.readback_slots_start`, `counts.readback_slots` | integer | the readback buffer's slots at the first frame and at the last |
| `counts.readback_high_water` | integer | most slots in flight at once |
| `counts.readback_bytes`, `counts.readback_bytes_max` | integer | what the buffer held at the end, and its bound |
| `counts.requests`, `counts.requests_outside_coverage` | integer | requests the corridor server answered, and those outside every declared coverage |
| `counts.capture_render_us_max` | integer | most µs any frame spent on the render thread for capture |
| `validity.valid` | boolean | §4 |
| `validity.reasons` | array of strings | closed set, §4; empty when valid |
| `validity.unevaluated` | array of strings | the reasons that could not be judged, §4; a run with any is not valid |
| `checker.version` | string | `<engine-version>` of the checker |
| `checker.options` | object | every detector option as resolved, defaults included (§5) |
| `files` | object | per file name: `{ "bytes": integer, "sha256": string }` |

### 3.4 `session.mcap`

**Conventions, as on every tape of tuile-tape** (exists today):

- Messages are `json` with `jsonschema` schemas, schema names `tuile.*`.
- Floats are in Rust's shortest round-trip form.
- 64-bit digests and ids are 16-digit hex strings.
- Log time is tuile-tape's frame stamp, `frame × 1/60 s`
  (`NANOS_PER_FRAME`, `crates/tuile-tape/src/lib.rs`).

**Keys on every new message** (to be written):

- `version`;
- `frame`, the drawn frame's ordinal from 0. It is not the step's index: a step
  draws no frame, one, or two;
- `step`, the log's step index, on every per-frame message and wherever the
  message comes from a budget step;
- `now_us`, on every budget and fetch message (below).

**Times**

- `*_us` are microseconds.
- On `/viewer/*` they are on the run's wall clock, with origin the first drawn
  frame.
- A budget or fetch message carries `now_us`: the budget's own clock
  (`StepRecord::now`) as the budget reads it, unconverted. `/budget/clock`
  gives that clock's reading at the run's origin, and a reader subtracts it.
- The log's own record time is the frame stamp. It is never used as a measure.
- An upload is stamped at the end of its frame, and the step that takes it in
  can run before that. So an upload's `now_us` may follow the `drawable` event
  of the same resource by up to one frame. The checker orders wanted, started,
  loaded, drawable and drawn strictly, and the upload within one frame.

**The budget sink never slows the run.** The topics are asked for by the
runner (`--budget-topics-queue N`); a run that does not ask pays nothing. The
tape is written by its own thread behind a queue of `N` messages. A full queue
drops the message, counts it per topic and never blocks; the counts are written
as `/budget/dropped`. A run whose counts are not all zero is invalid (§4).

**Resources**

- A resource is written as a string: `mesh/<tile>`,
  `drape/<tile>/<layer>/<level>` or `sea/<tile>/<layer>/<level>`.
  - `<tile>` is the `TileId` as 16 hex digits
    (`crates/tuile-budget/src/tile_id.rs:31`; terrain payload: level at
    bit 54, x at bit 27, y at bit 0).
  - `<layer>` is the `LayerId` in decimal (`crates/tuile-budget/src/types.rs:218`).
  - `ResourceId` itself is at `crates/tuile-budget/src/types.rs:271`.
- Generations are integers.

| Topic | Schema | Writer | Rate | Fields (units) | State |
|---|---|---|---|---|---|
| `/camera` | `tuile.Camera` | tape sink | every drawn frame | `position` [m, ECEF], `direction`, `up` (unit), `fovy` (rad), `hold` (frames) | exists today, `crates/tuile-tape/src/lib.rs:169` |
| `/clock` | `tuile.Clock` | tape | once | `start_utc` (Unix s), `seconds_per_frame` (s) | exists today, `crates/tuile-tape/src/lib.rs:30` |
| `/viewer/frame` | `tuile.ViewerFrame` | tape sink | every drawn frame | `wall` (Unix s), `instant` (Unix s), `rate`, `offset` (s), `viewport` (px), `scale`, `render_origin` (m, ECEF) | exists today for a window (`crates/tuile-tape/src/session.rs:44`, written at `crates/tuile-viewer/src/app/tape.rs:186`); written for each drawn frame of a headless run (#515) |
| `/viewer/uploads` | `tuile.ViewerUploads` | tape sink | every drawn frame | as `UploadFrame` (`crates/tuile-tape/src/session.rs:50`): bytes, counts, `encode_gpu_us`, `upload_wall_us` | exists today for a window; written for each drawn frame of a headless run (#515) |
| `/viewer/pace` | `tuile.ViewerPace` | headless log | every drawn frame | `drawn` (frames drawn so far), `frame_us` (render thread µs for the frame). With a tape: `pace` (`"wall"`/`"frame"`), `tape_frame` (the tape frame at or before the instant whose pose was drawn), `tape_s` (s since the tape's first pose; left out when the tape states no period and is flown a pose a frame). With a streaming capture: `capture_us` (render thread µs spent on capture, a grown slot's allocation included), `captured` (whether this frame got a slot), `readback_in_flight` (slots in flight after it) | written (#503, whole in #515) |
| `/viewer/capture` | `tuile.ViewerCapture` | headless log | once, when the log closes | the capture's verdict (§4): `valid`, `reasons`, `unevaluated`; `frames_drawn`, `frames_captured`, `frames_refused` (no slot at the bound), `frames_lost` (handed over and not delivered); `readback_slots_start`, `readback_slots`, `readback_grown_at` (frames), `readback_high_water`, `readback_bytes`, `readback_bytes_max`; `capture_us_p99`, `capture_us_max`, `capture_bound_us` (absent when it could not be derived), `hold_frames`; `depth`: {`p50_us`, `p99_us`, `period_s`, `slots`}, what the starting depth was derived from; `latency`: {`p99_us`, `max_us`}, the run's own | written (#515) |
| `/state` | `tuile.HeadlessState` | headless log | every step | the scripting snapshot, the metrics, the eyes' scans | exists today, `crates/tuile-viewer/src/control/log.rs:97` |
| `/budget/step` | `tuile.Observed` | headless observer | every step | the budget's aggregates | exists today, `crates/tuile-viewer/src/control/log.rs:153` |
| `/budget/need` | `tuile.BudgetNeed` | budget sink | every step | `tiles`: [{`tile`, `class`, `level`, `parent` (when it has one), `list` (`drawn`/`blocker`/`ancestor`/`candidate`: the need's `Membership`, `crates/tuile-budget/src/need.rs`), `present` (bool: `list` is `drawn` or `blocker` — the present view's own want, without the fallback ancestors and without what is asked ahead), `drapes`: [{`layer`, `max_level`}] the level the need reaches per layer, `distance_m`, `sse_excess`}] | written (#512) |
| `/budget/events` | `tuile.BudgetEvents` | budget sink | every step | `events`: [{`kind` (`loaded`/`failed`/`store_miss`/`drawable`/`discarded`/`compressed`, `BudgetEvent`), `resource`, `generation`, `bytes`, `failure` (on `failed`)}] | written (#512) |
| `/budget/decisions` | `tuile.BudgetDecisions` | budget sink | every step | `start`: [{`resource`, `generation`, `class`, `source`, `level` (drape and sea only: a mesh's id holds none)}]; `cancel`, `deliver`, `compress`: [{`resource`, `generation`}]; `evict`: [{`resource`, `reason` (where the step's score records carry one)}]; `release`: [`resource`]; `cancels_by_reason`, `evictions_by_reason`: {reason: count} over the step | written (#512) |
| `/budget/exchanges` | `tuile.BudgetExchanges` | budget sink, plus the fetcher's count (below) | every step that tried one | one entry per attempt (below) | to be written (L0, after #480) |
| `/budget/frame` | `tuile.BudgetFrame` | budget sink | every drawn frame | the `FrameRecord`: `render_frame`, `generation` (the step whose draw set was drawn), `uploaded`: [{`resource`, `bytes`}], `deferred`, `deferred_encode`, `upload_wall_us`, `eyes`: [{`lost`, `bare`}] | written (#512) |
| `/budget/draw` | `tuile.BudgetDraw` | budget sink | every step whose draw set changed (an item's mesh, role or drapes; the fade alone does not count) | `items`: [{`index`, `mesh`, `role` (`exact`/`held`/`fallback`, `crates/tuile-budget/src/decisions.rs:37`), `drapes`: [{`layer`, `resource`, `level`, `need`}] as the `DrawSet` has them}], `fade_us` | written (#512) |
| `/fetch/cancels` | `tuile.FetchCancels` | the loader's watch | every cancel it carried out | `resource`, `generation` | written (#512) |
| `/fetch/done` | `tuile.FetchDone` | the loader's watch | every load it handed over | `resource`, `generation`, `bytes` (as delivered) | written (#512) |
| `/budget/clock` | `tuile.BudgetClock` | budget sink | once, the log's first message | `budget_us_at_origin`: the budget clock's reading at the run's origin | written (#512) |
| `/budget/dropped` | `tuile.BudgetDropped` | budget sink | once, when the log closes | per topic, the messages the writer's queue refused | written (#512) |
| `/budget/handover` | `tuile.BudgetHandover` | budget sink | once, when the log closes | `step`: {`calls`, `total_us`, `worst_us`}, what the step observer's whole call cost the thread that decides; `topics`: per topic {`offered` (dropped ones included), `total_us`, `worst_us`}, what copying its record and offering it cost the thread that produced it | written (#512) |

**`/budget/exchanges`: one entry per exchange attempt**

The exchanges are those of #480: a present need taking a load's slot or a
transit's credit.

| Field | Meaning |
|---|---|
| `step_us` | when the attempt happened |
| `kind` | `"load"` (a slot) or `"transit"` (a transit allowance) |
| `class` | the class |
| `waiter.resource` | the work that asked |
| `waiter.urgency` | its urgency, where the exchange's own record states one |
| `waiter.present` | bool: a present need |
| `victim.resource`, `victim.generation`, `victim.level` | the work given up, null when refused before a victim was found |
| `victim.bytes_full` | its full size as the budget costs it |
| `victim.bytes_landed` | see the rule below |
| `allowance_before_bytes`, `allowance_after_bytes` | the class's transit allowance around the attempt |
| `outcome` | `"made"` or `"refused"` |
| `refused_because` | closed set: `"no_exchangeable"` (nothing out of every need in flight), `"exhausted_this_step"` (the step already found none), `"batch_step"` (a batch step exchanges nothing) |

**Who writes landed bytes.** The budget never writes bytes landed: it does not
know them. The tape sink fills `victim.bytes_landed` from the fetcher's progress
counter for that `(resource, generation)` at the step, or null if the fetcher
has none. The fetcher's own `/fetch/cancels` carries the final count.

**Joins**

- A cancel carries its `generation`. A later landing of the same resource
  (`/budget/events` `loaded`) with a **higher** generation is a new attempt.
  One with the **same** generation is a late landing of the cancelled one.
  No side table is needed.
- A start that found no slot is not recorded. The checker derives it: a
  resource is waiting at a step when it is `present` in `/budget/need`, has had
  no `start` since it entered the need, and is not yet drawn `exact`.

**What the log does not carry.** The budget records none of these, so they are
left out, never written as null or zero:

- an urgency, on a need or on a start (`list` is what the need gives);
- a reason on a single cancel, and on an evict whose score record has none
  (the step's counts by reason are there);
- the first byte of a response, its bytes on the wire, the bytes landed when a
  load is cancelled, and a response's stated size. In a bench run these come
  from the corridor server's own request log (§3.1), which sees every request.

### 3.5 `aux.mcap`

Per-pixel planes at `1 / aux_divisor` of the frame's size: `aux_divisor` is 4
by default, a runner option. Each is a **point** sample of the real pass's
targets, not an average, so an id is never a blend of two. All to be written (L5).

**Messages**

- Plane messages have schema encoding `""` (raw), schema name
  `tuile.AuxPlane`.
- Each message is a 16-byte little-endian header, `frame` u64, `width` u32,
  `height` u32, then the rows, top first, tightly packed.
- Chunk compression is zstd.

| Topic | Rate | Pixel (little-endian) | Meaning |
|---|---|---|---|
| `/aux/ids` | every drawn frame | 2 × u32 | **R**: index + 1 of the draw item in `/aux/draws` for that frame; 0 means no ground at that pixel (sky, or a hole). **G**: low 16 bits, imagery level + 1 the base layer's drape shows at that pixel after the shader's fallback (0: bare); high 16 bits, the drape cross-fade weight × 65535 |
| `/aux/depth` | every drawn frame | u16 | `round(depth_steps_per_octave × log2(d / 1 m))`, where *d* is the distance from the eye in metres, clamped to [0, 65535]; 0 where nothing was drawn. Default `depth_steps_per_octave` is 2048: 32 octaves, about 0.034 % relative precision (34 cm at 1 km) |
| `/aux/luma` | every drawn frame | u8 | BT.709 luma of the displayed (sRGB-encoded) picture, after the overlays |
| `/aux/draws` | every drawn frame | JSON, `tuile.AuxDraws` | `items`: [{`index`, `mesh`, `tile_level`, `role`, `drapes`: [{`layer`, `resource`, `level`, `own` (bool: the tile's own drape, not an ancestor's)}]}] for the draw set the frame drew |

### 3.6 `lifecycle.parquet`

**One row per `(resource, generation)`**: one attempt to have a resource. A
resource that is wanted but never started has one row, with generation null.
Written by the checker. To be written (L8a).

| Column | Type | Unit / values | Source |
|---|---|---|---|
| `resource` | utf8 | §3.4 | |
| `kind` | utf8 | `mesh`, `drape`, `sea` | |
| `class` | utf8 | `terrain_mesh`, `drape`, `sea`, … | |
| `tile` | uint64 | `TileId` | |
| `tile_level` | uint32 | | |
| `layer` | uint16, nullable | | |
| `imagery_level` | uint32, nullable | | |
| `generation` | uint64, nullable | | |
| `list_first` | utf8 | `drawn`, `blocker`, `ancestor`, `candidate`: the need's list when first wanted | `/budget/need` |
| `present_first` | bool | first wanted by the present view | `/budget/need` |
| `wanted_us` | int64 | the step the resource entered the need for the wait this attempt serves; attempts that follow one another without the resource leaving the need share it | `/budget/need` |
| `requested_us` | int64, nullable | `start` | `/budget/decisions` |
| `source` | utf8, nullable | `network`, `store`, … | `/budget/decisions` |
| `first_byte_us` | int64, nullable | the first byte left the server; null for a store read | `/server/requests` |
| `fetched_us` | int64, nullable | the loader handed the load over | `/fetch/done` |
| `decoded_us` | int64, nullable | `loaded`: decoded and handed to the budget | `/budget/events` |
| `drawable_us` | int64, nullable | | `/budget/events` |
| `uploaded_us` | int64, nullable | first frame that uploaded it | `/budget/frame` |
| `first_drawn_us`, `first_drawn_frame` | int64, uint64, nullable | first frame whose draw set holds it | `/aux/draws` |
| `first_drawn_role` | utf8, nullable | | `/aux/draws` |
| `first_exact_us` | int64, nullable | first frame it was drawn as `exact` | `/aux/draws` |
| `replaced_us` | int64, nullable | last frame it was drawn while its tile went on being drawn by another resource | `/aux/draws` |
| `evicted_us` | int64, nullable | | `/budget/decisions` |
| `cancelled_us`, `cancel_reason` | int64, utf8, nullable | the reason only when every cancel of that step has the same one (`cancels_by_reason`) | `/budget/decisions` |
| `bytes` | uint64 | full size as costed | `/budget/events` |
| `bytes_landed` | uint64, nullable | at a cancel: what the server had sent when the client closed | `/server/requests` |
| `outcome` | utf8 | `drawn`, `cancelled`, `failed`, `evicted_undrawn`, `pending_at_end` | |

### 3.7 `anomalies.parquet` and `summary.json`

**`anomalies.parquet`**: **one row per drawn frame per detector**, rows with
zero pixels included. Written by the checker. To be written (L8a–e).

| Column | Type | Unit / meaning |
|---|---|---|
| `frame` | uint64 | drawn frame index |
| `tape_s` | float64 | from `/viewer/pace` |
| `wall_s` | float64 | seconds since the first drawn frame |
| `frame_s` | float64 | the frame's wall duration: until the next drawn frame |
| `detector` | utf8 | `hole_missing`, `hole_coarse`, `hole_texture_late`, `flicker`, `texture_change`, `vertex_change` |
| `pixels` | uint32 | aux pixels flagged |
| `fraction` | float32 | `pixels` over the aux plane's pixels |
| `magnitude` | float32, nullable | the detector's unit (§5) at the worst flagged pixel |
| `events` | uint32 | separate connected regions flagged |
| `worst_resource` | utf8, nullable | the resource under the worst flagged region |
| `segment` | uint16 | the scenario segment the frame's `tape_s` falls in (`flight.parquet`, §3.8) |
| `ground_speed_mps` | float32 | the camera's speed over the ground at `tape_s`, interpolated from `flight.parquet` |
| `agl_m` | float32 | the camera's height above the ground at `tape_s`, interpolated from `flight.parquet` |
| `level_from`, `level_to` | uint32, nullable | on `flicker`, `texture_change` and `vertex_change` rows with `events` > 0: under the worst flagged region, the level drawn in the previous frame and the level drawn in this one. The drape's imagery level for `texture_change`, the mesh's tile level for `vertex_change`, and for `flicker` the two identities' levels |
| `role_to` | utf8, nullable | same rows: the role of the draw item now under the worst region (`exact`, `held`, `fallback`) |
| `after_cancel` | bool, nullable | same rows: the resource now drawn under the worst region had an earlier generation cancelled |

The per-frame columns (`tape_s`, `wall_s`, `frame_s`, `segment`,
`ground_speed_mps`, `agl_m`) repeat on each detector's row of the frame.

The cause of a visible change is read from the last four columns, not stored
as a name: a finer level arrived (`level_to` > `level_from`), a coarser one
came back (`level_to` < `level_from`), or another resource of the same level
took the place; and whether it follows a cancel.

**`summary.json`**: the five figures in the owner's order. Each figure is one
number plus its parts; all are computed over the frames of the flight, holds
included. To be written (L8a–e).

1. **`holes`**
   - Value: `screen_seconds`, Σ over frames of `fraction × frame_s` for the
     three hole detectors together, a pixel counted once. Unit: screen-seconds
     (one screen-second is the whole screen wrong for one second).
   - Parts: `missing`, `coarse`, `texture_late` (same unit), and `share`,
     `screen_seconds` over the flight's duration.
2. **`download_delay`**
   - Over the `lifecycle.parquet` rows whose `present_first` is true, one
     value per `(resource, wanted_us)`: the earliest `first_exact_us` among
     the rows that share them, minus `wanted_us`, in seconds. A cancelled
     attempt followed by another is one wait, not two.
   - Value: `p95_s`.
   - Parts: `p50_s`, `max_s`, `never_drawn` (the count of such
     `(resource, wanted_us)` with no `first_exact_us` at all: the view moved
     on, or the run ended, first), and per `tile_level`
     `{p50_s, p95_s, count}`.
3. **`flicker`**
   - Value: `per_minute`, the count of flicker events (§5) per minute of flight.
   - Parts: `id_events`, `luma_events`.
4. **`texture_change`**
   - Value: `per_minute`, visible drape changes per minute.
   - Parts: `p95_delta_luma` (code values of the 8-bit luma plane).
5. **`vertex_change`**
   - Value: `per_minute`, visible geometry changes per minute.
   - Parts: `p95_px` (screen pixels of displacement).

`summary.json` also carries `schema` (1), `run` (`<run-id>`) and `valid`.

**`timeline.json`**: what the comparison page reads in place of the Parquet
files, so that a browser needs no Parquet reader. Written by the checker
beside `anomalies.parquet`, from the same rows, one file per run. To be
written (L8a–e); until then the page's sample runs carry it.

```json
{
  "schema": 1,
  "run": "<run-id>",
  "scenario": { "name": "<scenario>", "digest": "<scenario-digest>" },
  "engine_version": "<engine-version>",
  "valid": true,
  "reasons": [],
  "pace": "wall",
  "wall_period_s": 0.03333333333333333,
  "tape_period": "1/30",
  "frames": 3,
  "tape_s": [0.0, 0.016, 0.033],
  "wall_s": [0.0, 0.016, 0.033],
  "frame_s": [0.016, 0.017, 0.016],
  "segments": [{ "kind": "hold", "start_s": 0.0, "end_s": 3.0 }],
  "ground_speed_mps": [0.0, 0.0, 0.0],
  "agl_m": [150.0, 150.0, 150.0],
  "detector_order": ["holes", "download_delay", "flicker", "texture_change", "vertex_change"],
  "detectors": {
    "hole_missing": { "pixels": [0, 0, 412], "fraction": [0.0, 0.0, 0.0032], "magnitude": [null, null, 1.0], "events": [0, 0, 2] }
  },
  "holes_fraction": [0.0, 0.0, 0.0032],
  "download_delay_s": [0.0, 0.41, 0.43],
  "download_waiting": [0, 3, 3]
}
```

- Every array has `frames` entries, and index *n* is sample *n* of
  `frames.mp4`, which is drawn frame *n*.
- `valid` and `reasons` are the verdict of §4; `pace` and `wall_period_s` are
  the manifest's `render.pace` and `render.wall_period_s`. `tape_period` is
  the tape's own period as the exact fraction it states, or null when it
  states none.
- `tape_s`, `wall_s`, `frame_s`, `ground_speed_mps` and `agl_m` are the
  columns of `anomalies.parquet`.
- `segments` are the scenario's segments in order, each with its kind and the
  tape instants it starts and ends at (`flight.parquet`): where on the flight
  a frame is, and under which motion.
- `detectors` has one entry per detector of `anomalies.parquet` (the example
  shows one), each with that table's `pixels`, `fraction`, `magnitude` and
  `events` columns.
- `holes_fraction` is the share of the aux plane flagged by any of the three
  hole detectors, a pixel counted once: the per-frame term of the `holes`
  figure. It cannot be derived from the three fractions.
- `download_delay_s` is, at this frame, the longest wait so far of a tile the
  present view wants (`present_first` true in `lifecycle.parquet`) that has
  not yet been drawn exact; 0 when none waits. `download_waiting` is how many
  such tiles wait at this frame. The `download_delay` figure of
  `summary.json` stays defined per tile; this pair is its reading along time.
- `detector_order` is the order of the page's strips, the owner's order. The
  `holes` strip reads `holes_fraction`, the `download_delay` strip reads
  `download_delay_s`, and the others read the detector of their name.
- A reader ignores keys it does not know and refuses a `schema` it does not
  know.

### 3.8 The scenario file

TOML, `scenario.toml`. Its digest is the first 16 hex digits of the SHA-256 of
its canonical form (keys sorted, numbers in shortest round-trip form); the
corridor digest it names is one of its keys, so a changed corridor is a changed
scenario. The waypoint syntax is `tuile-tape`'s (#494).

Read and composed by `tuile-bench scenario <file> <out-dir> --terrain-url <url>`,
which reads the ground from the terrain it is given and writes, under
`<out-dir>`, the three objects of §3.2 at their keys:
`scenarios/<name>/<digest>/{scenario.toml, tape.mcap, flight.parquet}`. The
runner uploads that directory as it is.

```toml
[scenario]
name = "pyrenees-low"
corridor = "pyrenees-central"
corridor_digest = "<16 hex>"
viewport = [1920, 1080]
refresh_hz = 60     # the tape's frame period on the wall is exactly 1/refresh_hz
pace = "wall"
fovy_deg = 45       # optional: 45 when left out
scene_instant_utc = "2026-06-21T10:00:00Z"
repetitions = 3

[network]
profile = "fibre"
seed = 1
latency_ms = { median = 40, p95 = 120 }  # log-normal, per request
bandwidth_mbps = 50                      # shared by every connection
concurrency = 16                         # requests the server answers at once
loss = 0.0                               # share of requests answered 503

[follow]            # tuile_tape::follow::Follow (#494)
lead_s = 2.0
smooth_s = 1.5
clearance_m = 60
# sample_s left out: one sample a frame

[[segment]]
kind = "hold"       # the camera still: the still frames of §5, always first
seconds = 3

[[segment]]
kind = "path"       # waypoints, speeds = ground speed over the plan track (m/s)
waypoints = [
  "0.10,42.80,agl=150:90,-6:120",
  "0.30,42.75,agl=120:110,-4:120",
]

[[segment]]
kind = "zoom"       # straight up or down along the local vertical
to_agl_m = 20000
seconds = 8

[[segment]]
kind = "orbit"      # around a point on the ground
centre = "0.14,42.94"
radius_m = 3000
agl_m = 800         # over the ground under the camera as it goes
turns = 1.0         # clockwise seen from above when positive
seconds = 30
# start_deg = 180   # only when it is the first moving segment
```

The values above show the syntax; they are not a flight whose segments join.
`crates/tuile-bench/scenarios/pyrenees-low.toml` is one that does.

**Waypoints**: `<lon>,<lat>,<height|agl=height>:<heading>,<pitch>[:<speed>]`,
in degrees, metres and m/s (#494).

**`flight.parquet`**: the flight as composed, one row per tape frame, written
by the composer beside the tape. The composer is the one place that knows
both the camera and the ground under it; the checker and the lab read the
motion from here instead of deriving it again.

| Column | Type | Unit / meaning |
|---|---|---|
| `tape_frame` | uint64 | the tape frame's index |
| `tape_s` | float64 | its instant: index × the tape's period |
| `segment` | uint16 | index of the scenario segment it belongs to |
| `segment_kind` | utf8 | `path`, `hold`, `zoom`, `orbit` |
| `lon_deg`, `lat_deg` | float64 | the camera's position |
| `height_m` | float64 | its ellipsoid height |
| `ground_m` | float64 | the ground's ellipsoid height under it, from the corridor's terrain |
| `agl_m` | float64 | `height_m − ground_m` |
| `ground_speed_mps` | float64 | speed over the ground track |
| `vertical_speed_mps` | float64 | positive upwards |
| `heading_deg`, `pitch_deg` | float64 | where the camera looks |
| `turn_rate_dps` | float64 | rate of change of the heading |

The speeds and the turn rate are backward differences, so a held camera reads
exactly zero. `segment_kind` is one of the four kinds above today; a reader
shows a kind it does not know by its name and never refuses a run for it.

**Rules**

- The first segment is a `hold`, at the pose where the segment after it
  starts: the still frames come before anything moves, and §5 derives its
  defaults from them. A scenario may state more holds.
- Each segment starts at the pose where the previous one ended. The composer
  refuses a scenario whose segments do not join: positions within 10 m,
  directions of look within 2°. Velocity is not continuous across a join.
- Every waypoint of a `path` states its height as `agl=`.
- An `orbit`'s `agl_m` is the height above the ground under the camera as it
  goes, not above the centre. An orbit that is the first moving segment
  states `start_deg`, the bearing of the camera from the centre; elsewhere
  the end of the previous segment fixes it. A `zoom` is never the first
  moving segment.
- The composer resolves every height above the ground against the corridor's
  own terrain archive, as the `Ground` handed to `plan_over`. The tape that
  comes out has ellipsoid heights only, and `tuile-tape` reads no terrain.
- The tape carries its wall frame period as an MCAP metadata record,
  `tuile.pace`, key `period`: an exact reduced fraction of a second such as
  `1/60`, never a float. In the scenario file `refresh_hz` is the source and
  the period is `1/refresh_hz`; a file that also states `wall_period_s` is
  refused unless the two agree.
  - The record is optional and additive: tapes without it are unchanged
    byte for byte.
  - Wall-clock playback reads it; failing that, it takes the period from
    the caller; failing that, it refuses to play (L1a).
  - Who drives chooses the pace, `Pace::Wall` or `Pace::Frame`, on both the
    app and the headless entry (L1b). The bench always drives `Pace::Wall`.

## 4. Validity of a run

**The invariant** (the picture: #515; the aux planes: L5): *every drawn frame
has its picture and its aux planes, and the render never waits on capture.*

**How the run holds it**

- Capture goes through `ReadbackRing` only: a frame's copy is asked for and
  the render goes on. A worker hands each frame, in order, to the run's sink
  (the encoder), and the black-ground scan runs there, off the render thread.
  The scripted, synchronous eye of the existing tests is the same mechanism
  with one slot and a waiting read.
- The readback buffer's starting depth is derived, not stated:
  `ceil(p99 / frame_period) + 1` slots.
  - `p99` is the latency of a calibration pre-roll: probe frames at the run's
    size, through the run's own path to the sink, on a device of their own
    before the application exists. It asks the world for nothing, and nothing
    of the scene moves before frame 0.
  - The pre-roll cannot know the run's latency. So when a frame finds every
    slot in flight, the buffer gains a slot and the frame is captured, without
    a wait, up to `readback_bytes_max`: a runner option with no default, set
    from the machine the run is on.
  - The allocation of a new slot is on the render thread and counted in
    `capture_us`, judged like the rest.
  - A slot holds the colour frame and the aux planes of the same frame
    together (L5).
- Only at that bound is a capture refused. The frame is still drawn without
  waiting, the sink is told of the gap in its place, and the run is invalid.
- A buffer that filled, grew and lost nothing is a valid run. The verdict says
  where it started, where it ended and at which frames it grew.
- The verdict is evaluated or the run is not valid: what could not be judged
  (no bound for want of two still frames) is listed in `validity.unevaluated`,
  and a run with anything there is not counted.
- Not measured yet: the card's own time for the copies. `capture_us` times the
  calls on the render thread, not what the card does behind them. A timestamp
  query around the frame's passes and the copies comes with the aux planes
  (L5).

**A run is invalid**, and says why in `validity.reasons`, when:

| Reason | Condition |
|---|---|
| `frame_missed` | `frames_captured < frames_drawn` (a frame refused at the bound, or handed over and not delivered), or `aux_frames < frames_drawn` |
| `readback_full` | any frame refused for want of a slot with the buffer at `readback_bytes_max` (`frames_refused > 0`) |
| `capture_slowed_render` | any frame's `capture_us` above `capture_bound_us`. The bound is a runner option, defaulting to the spread of `frame_us` over the run's hold frames (its 99th percentile minus its median): capture work smaller than the frame's own jitter cannot be what slowed it |
| `corridor_incomplete` | any request for a tile inside a layer's declared coverage that no archive holds (§3.1) |
| `source_outside_corridor` | any request to the loopback server for a route that is not the corridor's, or any request leaving the loopback |
| `tape_unfinished` | the run ended before the tape's last pose |
| `topics_dropped` | any count of `/budget/dropped` above zero: the lifecycle would be read from a log with gaps |
| `no_hold` | the scenario has no still frames to derive the detectors' defaults from, and no option replaced them |

An invalid run is kept and shown, marked invalid. It is never counted in a
comparison.

## 5. Detectors

Every threshold is a checker option (`tuile-bench check --<option>`). Its
resolved value is written to `manifest.json` (`checker.options`).

**Still frames** are the consecutive frame pairs inside a `hold` segment whose
camera is unchanged and whose `/aux/draws` table is identical. Their
differences are the run's own noise: the bench's floor for what counts as a
visible change. Defaults come from that noise, never from a literal. Where a
quantum of the format is the floor (one level, one code value, one aux pixel),
the quantum is the default.

| Detector | Reads | Flags an aux pixel when | Options and their defaults |
|---|---|---|---|
| `hole_missing` | `/aux/ids`, `/aux/depth`, `/camera`; `/budget/frame` `eyes.lost` as a cross-check | R = 0 and the pixel's ray from the camera meets the ellipsoid | none: one aux pixel is the quantum |
| `hole_coarse` | `/aux/ids`, `/aux/draws`, `/budget/need` | the drawn mesh's `tile_level` is below the level the need wants at that place (the deepest wanted tile whose footprint contains the drawn tile) by at least `min_level_deficit` | `min_level_deficit`: 1, the quantum of a level |
| `hole_texture_late` | `/aux/ids` G, `/aux/draws`, `/budget/need` | the drape level shown is below the drape level wanted for that tile and layer by at least `min_level_deficit`, or is 0 (bare); `/budget/frame` `eyes.bare` as a cross-check | shares `min_level_deficit` |
| `flicker` (id) | `/aux/ids`, `/aux/draws` | the pixel's (mesh, drape) identity goes A → B → A within `flicker_window_frames` | `flicker_window_frames`: the frames drawn within the draw set's fade (`/budget/draw.fade_us`): a return inside one fade is flicker |
| `flicker` (luma) | `/aux/luma`, `/aux/depth`, `/camera` | the reprojected luma change changes sign twice within `flicker_window_frames`, each time by more than `luma_noise` | `luma_noise`: the `luma_quantile` quantile of the still pairs' absolute luma differences, at least one code value; `luma_quantile`: 1.0 (the largest) |
| `texture_change` | `/aux/ids` G, `/aux/luma`, `/aux/depth`, `/camera` | the drape identity at the pixel changed from the previous frame, and the luma reprojected from the previous frame by depth and camera differs by more than `luma_noise` | shares `luma_noise` |
| `vertex_change` | `/aux/ids` R, `/aux/draws`, `/aux/depth`, `/camera` | the mesh at the pixel changed from the previous frame, and the previous frame's depth, reprojected, lands more than `vertex_px` screen pixels from where the new depth puts the same ground | `vertex_px`: the larger of one aux pixel (`aux_divisor` screen pixels) and the `depth_quantile` quantile of the still pairs' reprojection error; `depth_quantile`: 1.0 |

**Events**

- An event is one connected region of flagged aux pixels (8-connectivity) in
  one frame. A region that persists over consecutive frames, overlapping its
  predecessor, is the same event.
- `flicker`, `texture_change` and `vertex_change` count events per minute.
- The hole figures integrate fractions (§3.7).

**Download delay** is not a pixel detector. It is the figure of §3.7, item 2,
computed from `lifecycle.parquet`.

## 6. Comparability

- **Frozen sources.** Runs of one scenario digest read the same archives,
  served by the run's own process.
- **Shaped network.** The loopback server applies the scenario's profile with
  its seed: latency per request, one bandwidth shared by all connections, a
  bound on the requests answered at once, a loss share. Two runs see the same
  distribution of network, not the internet's mood.
  - A request's latency and whether it is lost are drawn from the seed and
    from what is asked (the route, the tile, how many times that tile has been
    asked), not from the order requests arrive in: the same request draws the
    same latency in every run of one build.
  - The link is one schedule shared by every answer, in pieces small enough
    that a small answer is not held behind a large one.
  - What the queue and the link add depends on what else is in flight, so it
    differs from run to run; the record states the three apart (§3.1).
- **Repetitions.** Three runs per (scenario, engine version). Each figure is
  shown as its median and its spread (min–max).
  - Two versions differ on a figure only when their ranges do not overlap.
  - An invalid repetition is replaced, not dropped silently: a pair of
    versions is compared only on three valid runs each.
- **Same GPU class.** Figures compare only when `host.gpu` and `host.driver`
  match. The page still shows two runs of different classes one above the
  other, under a banner saying that the difference picture mixes hardware
  with engine changes; it does not compare their figures.
- **Alignment by tape instant, never by frame number.**
  - On the wall clock, frame *n* of one run and frame *n* of another show
    different poses.
  - Each drawn frame records the `tape_s` it drew (`/viewer/pace`). For each
    frame of the run *before*, the run *new* shows its frame of nearest
    `tape_s`. A gap larger than half of the *new* run's frame duration at
    that point is shown as "no frame at this instant", which is itself
    information.
- **Frame-exact video.** `frames.mp4` has no B-frames and a key frame every
  `gop` frames, so sample *n* in decode order is drawn frame *n*. The page
  decodes by sample with the browser's video decoder API, not by seeking a
  `<video>` element, and computes the diff in a shader on the two decoded
  frames. The stack is: top = before, middle = diff, bottom = new. Each run
  gets its anomaly strip.

## 7. Lots

One pull request each, test seen red first. "Free" means no choice in this
document holds it back.

| Lot | What | Red test | Hours | Depends on | State |
|---|---|---|---|---|---|
| L0 | Budget sink: `/budget/need`, `/budget/events`, `/budget/decisions`, `/budget/draw`, `/budget/frame`; the fetcher's `/fetch/done`, `/fetch/cancels` | a headless fixture run reads back one tile's wanted → started → loaded → drawable → uploaded → drawn chain | 10 | — | free |
| L0x | `/budget/exchanges` | a forced exchange reads back with its victim, its allowance before and after, and a refused one with its reason | 4 | #480 | after #480 |
| L1a | `tuile-tape`: optional `tuile.pace` metadata, sampling a pose by instant | an old tape round-trips byte for byte; a pose at an instant between two frames is their interpolation; a tape with no period and no caller's period is refused | 4 | — | free |
| L1b | `tuile-viewer`: `Pace::Wall` / `Pace::Frame` on the app and the headless entry; `/viewer/pace` | with a refresh slower than the tape, a wall-paced run ends at the tape's duration and draws the poses of the wall instants | 5 | L1a | after L1a |
| L2 | Headless capture through the readback buffer; `/viewer/frame`, `/viewer/uploads` in the headless log; the invariant of §4 as part of the verdict | a sink made slow makes the run invalid with `readback_full`, and no frame waits | 8 | — | free |
| L3 | Waypoints at a height above the ground | `crates/tuile-tape/tests/agl.rs` | — | — | #494, in review |
| L4 | Capture → the film's hardware encoder, H.264 with no B-frames; a software encoder where no card is present | mp4 sample count equals drawn frames | 6 | L2 | after L2 |
| L5 | Aux targets in the real pass: ids, depth, luma; `/aux/draws` | on a fixture, the centre pixel's id is the draw item drawn there | 14 | L2 | after L2 |
| L6 | Corridor bake (GLO-30 → quantized-mesh, orthos → PMTiles) and the shaped loopback server | on loopback, the measured latency and bandwidth fall within the profile's spread | 12 | — | free |
| L7 | `tuile-bench` crate; scenario composer | a synthetic ground: the path at `agl=300` stays at 300 m ± the follow tolerance; segments that do not join are refused | 6 | L3 | after #494 |
| L8a–e | Checker: lifecycle and `hole_missing`; `hole_coarse` and `hole_texture_late`; `flicker`; `texture_change`; `vertex_change` | each one: a synthetic session with one known hole, flicker or pop is found where it is, and a still one finds nothing | 5 × 5 | L0, L5 | after L0, L5 |
| L9 | Runner beside the headless runner; manifest; validity | a local directory store receives the full layout of §3.2, `manifest.json` last | 8 | L1b, L2, L4, L6 | after those |
| L10 | Launch from CI: image built per commit, job run by federated identity | the launcher's assembled request for a commit; the batch API's dry run | 8 | L9 | after L9 |
| L11 | `integrations/bench/`: bucket, job, access policy, image build | an apply previews with no change on a second run | 6 | L9 | after L9 |
| L12 | Edge worker and page | range and listing answers of the worker; the tape-instant alignment function | 18 | L8, L11 | after L8, L11 |
| L13 | `lab/bench`: package and three notebooks: the lifecycle waterfall per level across versions; deficit along the trajectory against speed and height above the ground; the anatomy of swaps (pop size against cause) | strict typing; a reader test on a small Parquet file | 8 | L8 | after L8 |

L0, L1a, L2 and L6 can start at once, in parallel.

## 8. What only the owner can do

The named services and their setup are written in `integrations/bench/` (L11);
this list says only what needs the owner's hand, once.

- Log the edge platform's command-line tool into the account that holds the
  project's domain.
- Enable the object store on that account and create the bench bucket.
- Issue two credentials limited to that bucket:
  - read and write, for the job, stored in the GPU platform's secret store
    under the name `tuile-bench-store`;
  - read-only, for the notebooks.
- Set up the access policy in front of the page: its team domain, its
  identity provider, the people allowed.
- On the GPU platform's project:
  - enable the image build service and federated identity for CI;
  - create the federated identity pool and its provider for this repository,
    or grant the roles that let the infrastructure program create them;
  - set a billing budget alert.
- In the repository's CI settings, set the variables (not secrets) naming the
  identity provider, the service identity and the project.
- Confirm the licences of §3.1 for the corridor's sources.

## 9. Open risks, and what is not verified

- **Measurements on one GPU class.** The bench measures the engine on its GPU
  class, not the owner's devices. Shared CPUs on a batch platform add noise;
  the repetitions are meant to absorb it, and three may prove too few.
- **"Decoded" may stay one stage with "loaded".** `BudgetEvent::Loaded`
  arrives decoded. Whether a separate decode timestamp is reachable without a
  new event is not verified.
- **The exchange vocabulary is not on `main`.** It comes from #480, still a
  draft: the `refused_because` set and the meaning of the allowance may move
  with it.
- **Estimated costs.**
  - The aux targets are estimated at under 0.5 ms a frame at 1080p on the
    bench's GPU.
  - Contention between the hardware encoder and the render is estimated, not
    measured.
  - About 150 to 250 kB of aux a frame after compression.
  - L2 and L5 measure all three.
- **Corridor size and staging.** The corridor is staged in memory. The limit
  of the batch platform's in-memory storage for a corridor of several
  gigabytes is not verified.
- **Licences.** The exact texts of the Copernicus DEM and PNOA licences, and
  their attribution strings, are to be checked against their publishers
  before the first archive is written.
- **Unverified claim in the film image.** The film image's build file says
  nothing in it has yet run on a card. This may be stale; the bench image is
  built from it.
- **Prices.** Not verified. Estimates: about US$0.50 per scenario of three
  repetitions, US$1 to US$2 per cold image build, and about 2 GB stored per
  run.
- **The headless observer may not see every drawn frame.** The headless
  `Observer` (`crates/tuile-viewer/src/control/log.rs:28`) sees steps, not
  frames. Whether every drawn frame is a step in a wall-paced run, so that
  `/viewer/*` and `/aux/*` line up one to one, is to be confirmed in L2.
