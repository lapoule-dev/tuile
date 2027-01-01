# 23 — The flight bench

The flight bench flies a scripted path, records every frame it draws, and finds
every anomaly in every frame. It flies it three times over, through the
**interactive** viewer: over the world terrain, over survey LiDAR and over 3D
Tiles content. Runs are kept by half, relief, scenario and engine version, so
the same path can be compared from one version to the next — and only ever
within one relief (§6).

**The film records no session, by definition.** A `session.mcap` is a
recording against the wall clock — when a frame was drawn, when a tile
arrived, when the budget decided something. The film has no wall clock: it
waits for every tile by design and each frame takes as long as it takes, so a
timeline of a film would measure the machine it ran on and nothing about the
engine. If the film is ever measured it will be by **aggregate figures** —
total render time, cost per frame, tiles read, peak memory — which is a
summary and not a recording. The `<half>` segment of the key (§3.2) stays, so
such a record would have somewhere to sit; nothing is designed for it now.
(MCAP carries a film's *plan*, which is an input, not a recording. The two
never meet.)

**The bench runs.** `tuile-bench scenario | corridor | point | serve` and
`tuile-bench-run run | check` are on `main`, with a scenario committed at
`crates/tuile-bench/scenarios/pyrenees-low.toml`. What is still missing is
named lot by lot in §7, which is the table to read; the summary below is only
its shape.

| Lot | State |
|---|---|
| L0, L1a, L1b, L2, L3 | on `main` — budget and fetcher topics, pace and sampling by instant, headless capture, waypoints above the ground (#494, #496, #503, #515) |
| L4 | written (#559): every drawn frame encoded while it is drawn, written as `/video` |
| L6 | #517 (corridor format, shaped server), #558 (the bake) |
| L7 | composer on `main` (#509, #514); flight topics #541 |
| L8a, L9 | written: `tuile-bench-run check` and `run` — one finished `session.mcap` with its manifest, checked before it is stored |
| L10, L11 | launching and the job's image written; federated identity and the CI workflow are not — a run is started by hand |
| L12, L13 | #592 (worker and page), #614 and #542 (the lab); both wait on L8 for real anomalies |
| L0x, L5 | not written — `/budget/exchanges`, and the aux targets that give `/aux/ids` |
| The history server | written — one binary (`tuile-bench-history`) reading the store by ranges, and the page in Leptos (`tuile-bench-page`) it serves. Not deployed: §8.1 |

Until L5 writes `/aux/ids`, a real run's hole rows are left **unevaluated**
rather than green: the checker says so in `validity.unevaluated`, and a summary
that reports no holes has not yet looked for them.

**A flight over a survey needs no change to the bench.** A corridor archive
knows exactly two roles, `Terrain` and `Imagery`
(`crates/tuile-raster-bake/src/corridor.rs`), and a scenario names a *corridor*,
not a source (`corridor = "pyrenees-central"`). So flying LiDAR means baking a
corridor from that survey and pointing a scenario at it — the bench neither
knows nor cares which service the heights came from.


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

The film is a mode of the bench, not a thing outside it: `tuile-film-*`
renders offline and each frame waits for its tiles, which is a different
measurement rather than a worse one. The two modes are recorded and read the
same way, and are never set against each other (§6).

It is not:

- **A device benchmark.** A run measures the engine on the bench's GPU class.
  Two runs compare only on the same class (§6), and the manifest names it.
- **A test against anything in production.** A run writes nothing anywhere
  but its own session, and asks a tile service for tiles exactly as a viewer
  does — a read, at a viewer's rate, through the run's own process (§3.1).
  It calls no other service, and nothing it reads is a service of its own.

## 2. Architecture

```text
scenario.toml ──composer──▶ tape.mcap (cameras, /flight/*) ─┐
corridor archives ───────────────────────────────────────────┤
                                                             ▼
                     runner (GPU batch job, one task)
   stage the corridor in memory ─▶ shaped loopback server ─▶ headless viewer, Pace::Wall
                                                              │ readback buffer (never waits)
                                                              ▼
              session.mcap: cameras, /flight/*, /viewer/*, /budget/*, /fetch/*,
                            /server/requests, /video, /aux/*
                                                              │
                         checker (bounded streams) ───────────┤ adds /anomalies,
                                                              │ tuile.bench.summary, tuile.bench.manifest
                                                              ▼
                      session.mcap, complete ──▶ object-store bucket
                              ◀── history server behind an access policy ── page
                                                              ▲
                                                   notebooks (lab/bench)
```

The **history server** (`crates/tuile-bench-history`) is the long-lived half:
one binary that reads the store and serves the page which sets one engine
version against the next.

- **It holds no state of its own.** It reads the object store and that is all:
  no database, no volume, nothing to back up, nothing to migrate. Several
  replicas answer the same thing, and one restarted has lost nothing but the
  contents of its cache. Every figure it serves is a figure some run wrote.
- **It reads by byte ranges, and caches what it decodes.** The `mcap` crate's
  sans-io readers ask for ranges and are handed them, so only the summary
  section and the chunks holding the topics a route needs leave the store. A
  finished run is immutable (§3.2), so the run's own key is a cache key that
  cannot go stale: no expiry, nothing to invalidate.
- **It checks no identity.** Who may reach it is decided in front of the
  hostname by the host's own access policy (§8.1). Nothing it serves reads a
  header, a cookie or a token, and no answer is shaped by who asked.
- **The refusals of §6 are its own**, returned with their reason in words and
  never as an empty page or a banner the page invents.

The page (`crates/tuile-bench-page`) is **Leptos compiled to wasm** and does
the comparison in the browser. Both halves are Rust and both build the module
that shapes the answers (`wire`), so a field renamed on one side does not
compile until it is renamed on the other: the page imports the contract's own
rules instead of restating them in another language, where they would drift
from what the checker writes.

**A run is one file**, its `session.mcap`. The pictures, the aux planes, the
flight as composed, the anomalies, the summary and the manifest are all in it:
nothing is written beside it. A resource's lifecycle is not a table: it is read
from the session's raw topics (§3.6).

| Part | Lives in | What exists today |
|---|---|---|
| Scenario composer: a scenario file becomes a tape | `tuile-bench` (new tool crate) | Waypoint paths (`crates/tuile-tape/src/waypoints.rs`). `agl=` waypoints and `WaypointPath::plan_over(&dyn Ground, &Follow)` in #494. Zoom and orbit generators exist only as subcommands of the `tuile-tape` binary (`crates/tuile-tape/src/bin/tuile-tape/zoom.rs`, `orbit.rs`). `tuile-tape` takes the ground it is handed and gains no dependency. |
| Wall-clock playback | `tuile-tape` (the tape's wall frame period, sampling by instant); `tuile-viewer` (`Pace` on the app and the headless entry) | Playback is frame-locked: one pose per drawn frame (`crates/tuile-viewer/src/app/tape.rs:124`, `Headless::fly` at `crates/tuile-viewer/src/control/mod.rs:758`). |
| Runner | beside the headless runner, `examples/wgpu-viewer` | `Headless` (`crates/tuile-viewer/src/control/mod.rs`). Its `step` (`:543`) runs on the wall's refresh, but its picture read blocks on the GPU every frame (`crates/tuile-viewer/src/app/offscreen.rs:135`). |
| Capture | `tuile-viewer` (readback buffer, aux targets, the run's sink writing `/video`); `tuile-film-native` (encoder) | `tuile_wgpu::ReadbackRing` (`crates/tuile-wgpu/src/readback.rs:140`) never waits and counts drops. A window's recording uses it (`crates/tuile-viewer/src/recording.rs:112`, `PictureSettings`: 30 fps, half scale, JPEG, `:134`) and writes its pictures on `/frame` (`Tape::push_picture`). The headless streaming capture hands every drawn frame to a `FrameSink` (#515). The film's hardware encode loop (`crates/tuile-film-native/src/encode.rs`, `nvenc.rs`). |
| Lifecycle topics | `tuile-budget` (records), `tuile-viewer` (tape sink), the fetchers (`/fetch/*`) | `BudgetObserver` (`crates/tuile-budget/src/observe.rs:167`), wired only in tests. `StepRecord` (`:93`), `FrameRecord` (`:134`), `BudgetEvent` (`:47`). Only `/budget/step` is on a tape, as aggregates (`crates/tuile-viewer/src/control/log.rs:153`). The planned topics are in `docs/explorations/graphics-budget-to-be-and-spec.md` (the MCAP session tape, §16). |
| Corridor and shaped server | `tuile-bench` (bake); the runner (serve) | `tuile_terrain::Grid` and `HeightfieldSource` serve quantized-mesh terrain from a grid (`examples/heightfield-serve`). The viewer takes sources by address (`--terrain-url`, `--imagery-template`: `crates/tuile-viewer/src/start.rs:521`). |
| Checker | `tuile-bench` | `tuile-record` diagnoses luma flicker and black ground (`crates/tuile-record/src/diagnose.rs`). `tuile_tape::scan::bare_ground` (`crates/tuile-tape/src/scan.rs:52`). |
| Bucket, job, image build, CI launch | `integrations/bench/` | The job and its image are written, on the film's pattern (`docs/22-film-jobs.md`): `integrations/bench/Dockerfile`, `integrations/bench/cloudbuild.yaml`, and the job itself declared outside this repository, launched by `tuile-launch-job bench`, whose job side is `tuile-bench-job` (`crates/tuile-farm`). The launch from CI by federated identity is not written (L10). |
| History server and comparison page | `crates/tuile-bench-history` (the binary), `crates/tuile-bench-page` (the page) | Written: the store read by ranges, the session's topics read chunk by chunk, the key and its refusals, the five figures with their medians and spreads, the strips, and the page in Leptos compiled to wasm. Not deployed (§8.1). An Astro page under `integrations/bench/web` reads an earlier, four-segment key; it is not deployed and not extended, and it goes when this one covers what it covers. |
| Notebooks | `lab/bench` (typed package, strict typing, `# %%` notebooks paired by role, as `lab/overzoom`); reads `session.mcap` only, with the `mcap` Python package | The package and its notebooks (#501). |

## 3. The data contract

### 3.1 Sources and the corridor

**The bench keeps no tiles.** It reads them from a tile service, by address,
as every other source in this engine is reached, and stores none of them: the
relief a run flies is whichever the service is pointed at, and the copy a run
would otherwise hold — of data that may be licensed to be served and not to be
kept — does not exist. No licence of a source is relied on here, because
nothing of a source is written.

That costs the one thing the copy bought, and it is bought back another way:

- **A service has a lifecycle.** It may evict, refresh or re-cut a tile
  between two runs. A corridor is therefore **no longer frozen by
  construction**.
- **A run proves what it read.** For every tile answered, the run records the
  identity the service gave it — the version or entity tag it states, and
  failing that the digest of the bytes themselves — in its own `session.mcap`,
  on `/server/requests` (`identity` below), and the manifest carries the
  digest of that whole set (§3.3).
- **A comparison says so out loud.** Two runs compare on figures only when
  their identity sets agree; where they differ, the page says which tiles
  moved and does not pretend the difference is the engine's (§6). A service
  that offers a pinned or versioned read is read that way and the pin is
  recorded; the digest record is the floor, not the goal.

| Role | Where a run reads it | Kept after the run |
|---|---|---|
| Terrain, every level | the tile service the run is pointed at, which serves quantized mesh with the `octvertexnormals` extension | nothing |
| Imagery, every level | the same service, by its own address | nothing |
| A relief of its own (a survey, tileset content) | the same service, another address — which is all a variant is (§3.2's `<relief>`) | nothing |

The service's address is configuration, given to the run; the credential it
takes, when it takes one, is read from the environment by the name the
configuration states, is never written into an image, a log, a manifest or
this repository, and is used for nothing but these reads. A run asks for a
tile when the viewer asks for it, once: a tile answered is not asked for
again within the run.

**A corridor mirrored from tile services.** `tuile-bench mirror` fills a
corridor from a description: terrain from an asset of the asset service
(quantized mesh), imagery from an address template. Every declared tile is
stored as it was served; one that cannot be had fails the bake. The asset
service's token is read from `CESIUM_ION_TOKEN` at bake time and is not in
the corridor. The table above states the sources of the open-data corridor;
a mirrored one states its own, per layer, in `corridor.toml`.
`pyrenees-ground` (`crates/tuile-bench/corridors/pyrenees-ground.toml`) takes
its terrain from Cesium World Terrain, which is **not open data**: it is used
under the asset service's terms, and its corridor stays in the bench's private
bucket.

A corridor is one directory of the bucket (§3.2):

- `corridor.toml`:
  - `name`;
  - a `[bounds]` table (degrees: `west`, `south`, `east`, `north`);
  - per layer: `role` (`terrain` or `imagery`), `source`, `licence`,
    `attribution`, `min_level`, `max_level` (30 at most), and optionally its
    own `bounds` as an inline table (the corridor's when left out);
  - per layer, where its tiles come from — `address`, the address of one tile
    with `{z}`, `{x}` and `{y}` in it, with `token_var` and `token_header`
    where the service takes a credential, and `name`, the layer's own: lower
    case letters, digits and `-`, unique in the corridor. This is how a run
    reads its ground;
  - at least one terrain layer and one imagery layer.

A layer may instead state `archive` (a `<layer>.pmtiles` beside
`corridor.toml`, the layer's name its file stem) with its `sha256`, checked
when it is staged. That form is what the bake of §7 writes from local files
and what a corridor of synthetic tiles is made of in the tests; it is not how
a deployed run is served, and a layer states one of the two, never both.
Where an archive is used its tiles are stored as they are served (no tile
compression; the header says so and is checked at opening): terrain as
quantized-mesh with the `octvertexnormals` extension on the geographic grid,
stored one level down as the tile server's own archives are, imagery as JPEG
on the web-mercator grid — which is also what the service answers with.

The corridor's digest is the first 16 hex digits of the SHA-256 of the raw
bytes of its `corridor.toml`, which names the archives by digest. A corridor is
opened only from a directory whose last two components are its name and that
digest, and each archive's SHA-256 is verified once, on the bytes that are
staged in memory and served. A scenario is refused against a corridor whose
name or digest is not the one it states. The format and the server are written
(L6). A corridor is baked from GeoTIFFs (`tuile-bench corridor`) or mirrored
from tile services (`tuile-bench mirror`).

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
| `identity` | what the service says this tile is — its version or entity tag, else the digest of the bytes answered; null for `layer.json` and for a miss. It is what makes two runs comparable (§6) now that no copy is kept |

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
runs/<half>/<relief>/<scenario>/<scenario-digest>/<engine-version>/<run-id>/session.mcap
```

A scenario is its file and its tape; the flight as composed is in the tape
(§3.8). A run is its `session.mcap` and nothing else (§3.4): the pictures, the aux
planes, the anomalies, the summary and the manifest are inside it.

**Identifiers**

- `<half>`: `viewer` today, and only that. The film records no session (§1),
  so nothing is ever written under `film`; the segment stays because an
  aggregate record of a film, if one is ever made, belongs somewhere and this
  is where. The half is the first component so that a lister walks one half at
  a time: a reader of the recorded half is never offered the other beside it,
  and a half that records nothing is not walked at all.
- `<relief>`: the relief flown over — `ground` (the world terrain as quantized
  mesh), `lidar` (survey LiDAR at its own resolution) or `tiles3d` (OGC 3D
  Tiles content, which needs the third role of §3.1). A corridor is one
  relief, and **two runs compare only over the same one** (§6). Three runs of
  one scenario, and all three execute.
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

- A run's `session.mcap` is written once, by its job, and stored only when
  it is complete: the checker has added `/anomalies`, the summary and the
  manifest (§3.3, §3.7) and closed the file with its summary section and
  footer. It is uploaded as one object.
- **A run is finished when its `session.mcap` is stored complete and carries
  the manifest.** A lister tells a finished run from an unfinished one
  without downloading the file, with two ranged reads:
  1. the last 37 bytes: the footer record (opcode `0x02`, 29 bytes) and the
     closing magic. A file without the magic there, or whose footer states a
     `summary_start` of 0, is unfinished;
  2. the summary section, from `summary_start` to the footer: its metadata
     index records must name `tuile.bench.manifest`. A file without it is
     unfinished.
  An unfinished run is ignored by every reader.
- Nothing is overwritten.
- There is no index file. Readers list by prefix with `/` as delimiter. This
  avoids races between parallel runs.
- The comparison page does not read the store: the **history server**
  (`crates/tuile-bench-history`) reads each run's `session.mcap` by ranged
  reads and renders the page from what it read. A run is told finished, and
  its manifest read, with the reads above and one more for the record itself
  — never a download. The store's bytes are never served as such: no route
  serves an object by its key, and the credential the server holds allows no
  write.
- **Half and relief are segments of the key, not fields of the manifest.**
  Every listing is a prefix listing, so a reader that wants the LiDAR runs of
  one scenario asks for one prefix, and never opens a run to find out it flew
  something else.
- **Two reliefs are never set against each other**, and that is a refusal
  rather than a label (§6). The server will not serve the pair, and says why.

The key is read and written by `crates/tuile-bench-history/src/key.rs` and
`crates/tuile-farm/src/bin/tuile-bench-job.rs`. The store itself is the
deployment's (§8.1).

### 3.3 The manifest

The run's identity and validity, inside `session.mcap`, as **one MCAP metadata
record** named `tuile.bench.manifest`. A metadata record is indexed in the file's
summary section, so a reader finds it with the ranged reads of §3.2 and reads
it with one more, without touching the data section.

- The record's map has two keys: `schema`, the manifest's schema as a decimal
  string (`"1"`), and `json`, the manifest itself: one JSON object, the
  fields below, nested at their dots (`scenario.name` is `"scenario":
  {"name": …}`), floats in shortest round-trip form.
- It is written once, by the checker, as the last record of the data section
  (after `/anomalies` and `tuile.bench.summary`), from what the runner and the
  viewer recorded. A file that carries it is finished (§3.2).
- A reader refuses a `schema` it does not know and ignores keys it does not
  know.

To be written (L9), except where marked.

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
| `capture.codec` | string | `"h264"`, or `"av1"` where no H.264 encoder is present (§3.4) |
| `capture.codec_string` | string | what a browser's decoder is configured with: `avc1.PPCCLL` or `av01.P.LLT.DD`, from the stream's configuration |
| `capture.backend` | string | the encoder that wrote `/video` |
| `capture.placeholders` | array | the drawn frames whose `/video` message is a placeholder picture (refused or lost) |
| `capture.qp` | integer | the constant quantiser |
| `capture.gop` | integer | drawn frames between key frames (§3.4, `/video`) |
| `capture.b_frames` | integer | always `0`, so video message *n* is drawn frame *n* |
| `capture.readback_slots` | integer | the readback buffer's depth, as derived (§4) |
| `capture.aux_divisor` | integer | the aux planes' pixel = `aux_divisor × aux_divisor` frame pixels |
| `capture.depth_steps_per_octave` | integer | the depth plane's quantisation (§3.5) |
| `network.profile` | string | its name |
| `network.digest` | string | SHA-256 (16 hex) of its canonical TOML |
| `network.seed` | integer | the shaping RNG's seed |
| `sources` | array | one object per layer: `role`, `source`, `licence`, `attribution`, `archive`, `sha256` |
| `read.tiles` | integer | tiles answered whose source stated an identity (§3.1) |
| `read.digest` | string | SHA-256 (16 hex) over every such identity, sorted: **what makes two runs comparable** now that no copy is kept. Two runs whose digests agree read the same world; where they differ the page shows the two side by side and does not difference them (§6) |
| `read.without_identity` | integer | tiles answered whose source stated no identity: what the digest does not cover |
| `counts.frames_drawn` | integer | frames the render loop drew |
| `counts.frames_captured` | integer | frames encoded into `/video` |
| `counts.video_messages` | integer | `/video` messages: every drawn frame, placeholders included |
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
| `checker.evaluated`, `checker.unevaluated` | array | the detectors of `/anomalies` the checker wrote rows for, and those it could not evaluate (a lot still to come, or a session without `/aux/ids`) |
| `checker.topics_dropped` | object or null | `/budget/dropped` as read; null when the log never closed its topics, and `topics_dropped` stays unevaluated |
| `session.sha256` | string | SHA-256 (hex) of the session's bytes before the checker added its records: what the run itself recorded |

There is no list of files: the run is one file, and its object's size is in
the listing.

### 3.4 `session.mcap`

The run's one file. The headless viewer's session log
(`crates/tuile-viewer/src/control/log.rs`, written through `tuile_tape::Tape`)
is its base; the runner, the capture and the checker add their topics and
records to it. Its contents:

| Part | Where | Written by |
|---|---|---|
| the camera, the viewer's frames, pace and verdict | `/camera`, `/state`, `/viewer/*` (this section) | the headless log |
| the budget and the loads | `/budget/*`, `/fetch/*` (this section) | the budget sink (#512) |
| the server's request log | `/server/requests` (§3.1) | the runner |
| the flight as composed | `/flight/segments`, `/flight/frame` (below) | copied from the tape when it is flown (§3.8) |
| the pictures | `/video` (below) | the capture's sink (L4) |
| the aux planes | `/aux/ids`, `/aux/depth`, `/aux/luma`, `/aux/draws` (§3.5) | the capture (L5) |
| the anomalies | `/anomalies` (below, §3.7) | the checker (L8) |
| the summary | metadata record `tuile.bench.summary` (§3.7) | the checker (L8) |
| the manifest | metadata record `tuile.bench.manifest` (§3.3) | the checker, last (L9) |

The checker cannot append to a closed MCAP file: it writes the run's
`session.mcap` again, every record of the recorded one in its order, then its
own topics in chunks of their own (so that a ranged reader fetches
`/anomalies` without the pictures), then `tuile.bench.summary` and `tuile.bench.manifest`,
then the summary section and the footer. The run's bytes before that are
named by `session.sha256` in the manifest.

**Conventions, as on every tape of tuile-tape** (exists today):

- **A stored session is protobuf**: message encoding `protobuf`, schema
  encoding `protobuf`, and each schema record holding the
  `FileDescriptorSet` of its message with everything it imports, as MCAP
  specifies it, so that a reader with none of this code decodes the file.
  The messages are `crates/tuile-bench-run/proto/tuile/bench.proto`, named
  `tuile.*`, their fields the keys of this section; every scalar is
  `optional`, so a field left out is absent and never zero, and an empty
  list or map reads as absent. `/state`, `/budget/step` and an observer's
  topic, whose shape is their writer's own, are `google.protobuf.Struct`
  (numbers as doubles). The video and `/frame` are the published
  `foxglove.CompressedVideo` and `foxglove.CompressedImage`. The aux planes
  are raw binary, schema encoding `""` and message encoding `tuile.binary`
  (§3.5). Metadata records keep their `json` value.
- The viewer and the composer write their own logs and tapes in JSON
  (`tuile-tape`); the runner writes them as protobuf into the session. A
  field a topic's message does not have fails the run: a topic grows in its
  `.proto` too. A reader tells the two apart by the channel's
  `message_encoding`, which is also how the sessions stored in JSON before
  this are still told from these.
- `Tape::replaying`, `tuile-record` and `lab/bench` read the JSON topics
  only: they do not read a protobuf session yet.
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

The flight's topics are the exception: they come from the tape, not from a
drawn frame or a step, and are keyed by `tape_frame` (below). `/video` keeps
the established video schema and is keyed by its MCAP `sequence` (below).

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
| `/server/requests` | `tuile.ServerRequest` | the runner, from the corridor server's sink | every request | §3.1 | the record exists (`crates/tuile-bench/src/server.rs`); written into the session in L9 |
| `/flight/segments` | `tuile.FlightSegments` | copied from the tape | once | below | to be written: in the tape (#510's composer, now), copied into the session when the tape is flown (below) |
| `/flight/frame` | `tuile.FlightFrame` | copied from the tape | once per **tape** frame | below | as `/flight/segments` |
| `/video` | `foxglove.CompressedVideo` | the capture's sink | every captured drawn frame | below | to be written (L4) |
| `/aux/ids`, `/aux/depth`, `/aux/luma`, `/aux/draws` | §3.5 | the capture | every drawn frame | §3.5 | to be written (L5) |
| `/anomalies` | `tuile.Anomaly` | the checker | per drawn frame, one per detector | below | to be written (L8) |

**Metadata records** (MCAP `Metadata`, indexed in the summary section):

| Name | Keys | Where | Written by |
|---|---|---|---|
| `tuile.pace` | `period` | the tape only; the session states the period in `/flight/segments` and the manifest | the composer (exists today) |
| `tuile.bench.summary` | `schema` (`"1"`), `json` | §3.7 | the checker (L8) |
| `tuile.bench.manifest` | `schema` (`"1"`), `json` | §3.3 | the checker, last (L9) |

#### `/flight/segments` and `/flight/frame`: the flight as composed

Written by the composer into `tape.mcap` (§3.8), beside `/camera`, and copied
into `session.mcap` when the tape is flown. They are the motion the scenario
asked for, keyed by **tape frame**, not by drawn frame: a reader joins them to
the drawn frames through `/viewer/pace` `tape_s` (interpolating between two
tape frames, or taking the tape frame at or before it, `tape_frame`).

Encoding: `json`, schemas `jsonschema`, in the tape; protobuf in the session,
as every topic there. In the
tape, a message's log time is its tape frame's stamp (`tape_frame ×
NANOS_PER_FRAME`, as `/camera`'s), `/flight/segments` at 0. In the session,
both are stamped at the step at which the tape began to be flown, like every
message pushed at that step: log time measures nothing.

`/flight/segments`, `tuile.FlightSegments`, one message:

| Field | Type | Unit / meaning |
|---|---|---|
| `version` | integer | `1` |
| `period` | string | the tape's frame period as its exact reduced fraction of a second (`"1/60"`), as `tuile.pace` states it |
| `frames` | integer | the tape's frames |
| `segments` | array | one object per scenario segment, in the scenario's order |
| `segments[].index` | integer | from 0 |
| `segments[].kind` | string | `hold`, `path`, `zoom`, `orbit`; a reader shows a kind it does not know by its name and never refuses a run for it |
| `segments[].first_frame` | integer | its first tape frame |
| `segments[].frames` | integer | its tape frames |
| `segments[].start_s`, `segments[].end_s` | number | s: the tape instants of its first and last frames |

`/flight/frame`, `tuile.FlightFrame`, one message per tape frame, in order:

| Field | Type | Unit / meaning |
|---|---|---|
| `version` | integer | `1` |
| `tape_frame` | integer | the tape frame's index, from 0 |
| `tape_s` | number | s: its instant, index × the tape's period |
| `segment` | integer | index of the scenario segment it belongs to |
| `segment_kind` | string | that segment's kind |
| `lon_deg`, `lat_deg` | number | degrees: the camera's position (f64) |
| `height_m` | number | m: its ellipsoid height |
| `ground_m` | number | m: the ground's ellipsoid height under it, from the corridor's terrain |
| `agl_m` | number | m: `height_m − ground_m` |
| `ground_speed_mps` | number | m/s: speed over the ground track at sea level |
| `vertical_speed_mps` | number | m/s, positive upwards |
| `heading_deg` | number | degrees from north through east, in [0, 360); 0 looking straight up or down |
| `pitch_deg` | number | degrees over the horizon |
| `turn_rate_dps` | number | degrees/s, positive clockwise seen from above |

Floats are written in shortest round-trip form, so an `f64` reads back bit
for bit. The speeds and the turn rate are backward differences over one tape
period (the first frame takes the second's), so a held camera reads exactly
zero.

**How the session comes to carry them.** `tuile_tape::Tape::replaying` keeps,
beside the cameras, every message of the tape on a topic under `/flight/`,
with its schema name, its JSON schema and its payload. When the headless
viewer is given a tape to fly (`Headless::fly`) while it writes a session log,
the log writes those messages, unchanged, into the session at that step,
before the first pose is flown. A tape without them adds nothing. Only the
`/flight/` prefix is carried: the tape's `/camera` is not copied (the session
writes the cameras actually flown), and nothing else of the tape is.

#### `/video`: the run's pictures

The captured frames, encoded as video, on one topic of the session. For a
bench run `/video` **is** the picture: there is no other.

- Topic `/video`, schema `foxglove.CompressedVideo`, the established MCAP
  schema for encoded video (its name is the one MCAP viewers already
  decode), protobuf, its schema embedded, like every other topic of the
  session.
- Payload, the schema's four fields:
  - `timestamp`: {`sec`, `nsec`}, equal to the message's log time;
  - `frame_id`: `"globe"`, as `/frame`'s;
  - `format`: `"h264"`, or `"av1"` from the software encoder, on a machine
    with no card or when it is asked for (the manifest's `capture.codec`
    says which);
  - `data`: one whole H.264 access unit, Annex B (start codes, no length
    prefixes), or one whole AV1 temporal unit (low-overhead OBUs, the
    sequence header OBU first on every key frame), as `bytes`.
- The stream: H.264, **no B-frames** (decode order is drawn order), constant
  quantiser, **one message per captured drawn frame**, in drawn order.
- **The encoder**: the machine's hardware one, H.264: VideoToolbox on a
  Mac, NVENC on an NVIDIA card (`tuile-bench-run`'s `nvenc` feature). A card
  that fails does not fall back to software: the run is invalid
  (`encoder_failed`).
- **Parameter sets in band**: every key frame's access unit carries the
  sequence and picture parameter sets (SPS, PPS) before its IDR slice, so
  every key frame is a decoder entry point and nothing is carried out of
  band. A decoder that needs a codec string (a browser's video decoder)
  derives `avc1.PPCCLL` from the first key frame's SPS (profile, constraint
  flags, level).
- **Key frame cadence**: drawn frame 0 is a key frame, then every `gop`-th
  drawn frame (`frame mod gop = 0`), `gop` being the manifest's
  `capture.gop`; and the first frame captured after a gap is a key frame too.
- **Keys and joins.** The established schema has no field for the
  contract's keys, so they are carried by the message's MCAP header:
  `sequence` is the drawn frame (`/viewer/pace` `frame`), and the log time is
  that frame × `NANOS_PER_FRAME` (as `Tape::push_picture` stamps the picture
  it is given, `crates/tuile-tape/src/session.rs`). A reader joins video
  message *n* to `/viewer/pace` `frame` *n*, which gives its `step` and
  `tape_s`, and to `/viewer/frame` for its wall time.
- **Seeking**: to show drawn frame *n*, a reader starts at the key frame at
  or before it, `gop · ⌊n / gop⌋` (or the first frame after a gap, if one
  falls between), reads `/video` from that frame's log time through the
  file's message index, and decodes forward to *n*.
- A frame the capture refused or lost (`frames_refused`, `frames_lost`) is
  a placeholder picture of one flat colour at its `sequence`, listed in the
  manifest's `capture.placeholders`, and the run is invalid (§4). The stream
  never skips a frame, so a decoder never meets a reference it was not given.

**`/frame` is absent from a bench session.** `/frame`
(`foxglove.CompressedImage`, one JPEG or PNG per picture) stays what a
window's recording and the headless log's `Pictures` write; a bench run asks
for neither (`Pictures::Never`), so its pictures are never stored twice.

What exists today (#515): the headless streaming capture reads every drawn
frame back through the readback buffer, never waiting, and hands it, in
order, to a `FrameSink` (`crates/tuile-viewer/src/app/capture.rs`), tagged
with its index among the frames drawn; no sink encodes or writes it. The run's
sink (#559) encodes the frames it is handed off the render thread into a
film, a gap (`missed`) a placeholder picture; when the run ends the runner
writes the film's samples into the session as `/video`, sample *n* at drawn
frame *n* (`crates/tuile-bench-run/src/video.rs`, L4).

#### `/anomalies`: the detectors' rows

Specified with the figures they make, in §3.7.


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

### 3.5 The aux planes

Topics of `session.mcap`, not a file of their own: the run is one file.
Per-pixel planes at `1 / aux_divisor` of the frame's size: `aux_divisor` is 4
by default, a runner option. Each is a **point** sample of the real pass's
targets, not an average, so an id is never a blend of two. All to be written (L5).

**Messages**

- Plane messages have schema encoding `""` (raw), schema name
  `tuile.AuxPlane`, message encoding `tuile.binary`.
- Each message is a 16-byte little-endian header, `frame` u64, `width` u32,
  `height` u32, then the rows, top first, tightly packed.
- The chunks that hold the planes are zstd-compressed; the video gains
  nothing from it (§9).

| Topic | Rate | Pixel (little-endian) | Meaning |
|---|---|---|---|
| `/aux/ids` | every drawn frame | 2 × u32 | **R**: index + 1 of the draw item in `/aux/draws` for that frame; 0 means no ground at that pixel (sky, or a hole). **G**: low 16 bits, imagery level + 1 the base layer's drape shows at that pixel after the shader's fallback (0: bare); high 16 bits, the drape cross-fade weight × 65535 |
| `/aux/depth` | every drawn frame | u16 | `round(depth_steps_per_octave × log2(d / 1 m))`, where *d* is the distance from the eye in metres, clamped to [0, 65535]; 0 where nothing was drawn. Default `depth_steps_per_octave` is 2048: 32 octaves, about 0.034 % relative precision (34 cm at 1 km) |
| `/aux/luma` | every drawn frame | u8 | BT.709 luma of the displayed (sRGB-encoded) picture, after the overlays |
| `/aux/draws` | every drawn frame | JSON, `tuile.AuxDraws` | `items`: [{`index`, `mesh`, `tile_level`, `role`, `drapes`: [{`layer`, `resource`, `level`, `own` (bool: the tile's own drape, not an ancestor's)}]}] for the draw set the frame drew |

### 3.6 The lifecycle, read from the session's topics

There is no lifecycle table and no lifecycle topic. A resource's lifecycle is
read, by the checker and by the lab alike, from the raw topics already in
`session.mcap`, joined by **resource** (the string of §3.4) and
**generation**. The checker reads the waits (below, **The wait**) for the
download delay (L8a, `crates/tuile-bench-run/src/check/delay.rs`): a wait
is opened by the need and closed by the first exact draw, the mesh for a
tile and, for a drape, the deepest level the tile's need asks on its layer.
The per-attempt columns are still to be written, for the lab (L13).

**The unit is the attempt**, `(resource, generation)`: one try to have a
resource. A resource wanted and never started is one attempt with no
generation.

**Times** are put on one clock before any join: a budget or fetch message's
`now_us` less `/budget/clock` `budget_us_at_origin` is µs since the run's
origin; `/viewer/*` times are on that clock already.

**The joins**

- A `start` of `/budget/decisions` opens an attempt: `(resource,
  generation)`, its `class`, `source`, and for a drape or a sea its `level`.
- `/fetch/done` and `/fetch/cancels` carry `(resource, generation)`.
- `/budget/events` carries `(resource, generation)` on every event.
- `/budget/decisions` `evict` carries the resource only: it ends the attempt
  of that resource that is resident at that step (the latest generation that
  was `drawable` and not evicted since).
- `/budget/frame` carries, per uploaded resource, its name only: an upload is
  the latest generation of that resource that was `drawable` at or before
  the frame.
- `/budget/draw` carries, per item, the mesh's resource and each drape's
  resource, without generation: what a draw set holds is the resident
  generation of each. `/budget/frame` `generation` is the step whose draw set
  the frame drew; the draw set in force at a step is the last `/budget/draw`
  with `step` at or before it. A frame therefore drew, for each item of that
  draw set, its mesh and drapes, with the item's `role`.
- A cancel followed by a landing (`/budget/events` `loaded`) of the same
  resource with a higher generation is a new attempt; with the same
  generation, a late landing of the cancelled one.
- **The wait.** A resource enters the need at a step whose `/budget/need`
  lists it (a mesh: its tile is listed; a drape `drape/<tile>/<layer>/<level>`:
  its tile is listed and that tile's `drapes` reach `level` on `layer`) after
  a step that did not. Attempts that follow one another without the resource
  leaving the need share that entry: one wait, whatever was cancelled in it.

**Where the joins are silent**, the checker and the lab read alike:

- a step without a `/budget/need` message keeps the need of the last one, so
  a need written on change reads as one written every step;
- an attempt started while its resource was not in the need (ahead of it)
  has no wait: its `wanted_us` is its start and `present_first` is false;
- a resource wanted and never started is named from its tile's need row:
  the mesh, and per layer the drape at the row's `max_level`;
- a resource whose name is not one of §3.4's forms is left out, not guessed;
- `/budget/frame` without `now_us` stamps what it drew and uploaded with no
  time; its frame number is kept.

**What each former column is read from**

| Former column | Read from |
|---|---|
| `resource`, `generation` | the join keys |
| `kind`, `tile`, `tile_level`, `layer`, `imagery_level` | the resource string (`TileId` bits: level at 54, x at 27, y at 0; the layer and the level are in a drape's or a sea's name) |
| `class`, `source` | `/budget/decisions` `start` |
| `list_first`, `present_first`, `wanted_us` | `/budget/need`: the step the wait began, the resource's tile `list` and `present` there |
| `requested_us` | `/budget/decisions` `start`: the message's `now_us` |
| `fetched_us` | `/fetch/done` `now_us` |
| `decoded_us` | `/budget/events` `loaded` (decoded and handed to the budget: one stage, §9) |
| `drawable_us` | `/budget/events` `drawable` |
| `uploaded_us` | the first `/budget/frame` whose `uploaded` names it (its `now_us`, or its `/viewer/frame` wall time) |
| `first_drawn_us`, `first_drawn_frame`, `first_drawn_role` | the first `/budget/frame` whose draw set (above) holds it, and the item's `role` |
| `first_exact_us` | the first such frame where the item's `role` is `exact` |
| `replaced_us` | the last such frame before one whose draw set holds another resource for the same tile (and layer, for a drape) |
| `evicted_us` | `/budget/decisions` `evict` |
| `cancelled_us`, `cancel_reason` | `/fetch/cancels` `now_us` (the loader carried it out), or `/budget/decisions` `cancel` (the budget decided it); the reason only when every cancel of that step has the same one (`cancels_by_reason`) |
| `bytes` | `/budget/events` `loaded` `bytes` (full size as costed); `/fetch/done` `bytes` as delivered |
| `outcome` | `drawn` (a first drawn frame), `cancelled`, `failed` (`/budget/events` `failed`), `evicted_undrawn`, `pending_at_end` |

**What the session cannot give per attempt**

- **The server's first byte** (`first_byte_us`) and **the bytes landed at a
  cancel** (`bytes_landed`). `/server/requests` (§3.1) is in the session, but
  it is keyed by route, level, x and y, with no resource and no generation:
  an imagery request serves every drape its footprint overlaps, and a tile
  asked twice is two requests with nothing naming the attempt. They are not
  read per attempt. What is used instead: `fetched_us` (the loader's hand-over)
  for the arrival; for the wire, `/server/requests` read on its own, per
  tile and per route (its latency, waits, `bytes_sent` and the cancels it
  saw), never joined to a generation.
- **What `/aux/draws` gave**: what a frame drew is read from the draw set in
  force (`/budget/draw` + `/budget/frame`), which is what the frame was asked
  to draw. Whether a resource covered any **pixel** — drawn but entirely
  hidden, or off screen — is not in those topics; it is in the aux planes
  (`/aux/ids` and `/aux/draws`, §3.5) once L5 writes them, and only the pixel
  detectors (§5) read it. `first_drawn_*`, `first_exact_us` and
  `replaced_us` are draw-set times, not pixel times.
- **A start that found no slot** is not recorded: a resource is waiting at a
  step when it is `present` in `/budget/need`, has had no `start` since its
  wait began, and is not yet drawn `exact`.

### 3.7 `/anomalies` and the summary

#### `/anomalies`

A computed topic of `session.mcap`: **one message per drawn frame per
detector**, messages with zero pixels included. Written by the checker (L8),
into the run's `session.mcap`, before the run is stored (§3.4: in chunks of
its own, after every recorded message). The detector is a field: one topic
for every detector, never a topic per detector. Written by the checker
(`crates/tuile-bench-run/src/check/`): `hole_missing`, `holes` and
`download_delay` since L8a; a detector not yet evaluated has no rows, and
the manifest's `checker.unevaluated` names it.

- Topic `/anomalies`, schema `tuile.Anomaly`, protobuf, as the session's
  other topics. A value the row does not have (`magnitude`, `level_from`…)
  is absent.
- For each drawn frame, its messages are written in the order of the
  `detector` list below; frames in drawn order.
- The log time is the frame's step stamp (`step × NANOS_PER_FRAME`), so the
  rows sit beside the step that drew the frame; it measures nothing.

| Field | JSON type | Unit / meaning |
|---|---|---|
| `version` | integer | `1` |
| `frame` | integer | the drawn frame, from 0: `/viewer/pace` `frame`, `/video` `sequence` |
| `step` | integer | the step that drew it (`/viewer/pace` `step`) |
| `tape_s` | number | s: the tape instant drawn, from `/viewer/pace`; left out when the frame drew none |
| `wall_s` | number | s since the first drawn frame, on the run's wall clock |
| `frame_s` | number | s: the frame's wall duration, until the next drawn frame (the last frame: the median of the others) |
| `detector` | string | `hole_missing`, `hole_coarse`, `hole_texture_late`, `holes`, `flicker`, `texture_change`, `vertex_change`, `download_delay` |
| `pixels` | integer | aux pixels flagged; for `holes`, flagged by any of the three hole detectors, a pixel counted once; 0 on `download_delay` |
| `fraction` | number | `pixels` over the aux plane's pixels; 0 on `download_delay` |
| `magnitude` | number or null | the detector's unit (§5) at the worst flagged pixel; null when nothing is flagged. On `download_delay`: s, the longest wait so far of a tile the present view wants that is not yet drawn exact (§3.6); 0 when none waits |
| `events` | integer | separate connected regions flagged (§5). On `download_delay`: how many such tiles wait at this frame |
| `worst_resource` | string or null | the resource under the worst flagged region |
| `segment` | integer | the scenario segment `tape_s` falls in (`/flight/frame`, §3.4) |
| `ground_speed_mps` | number | m/s: the camera's speed over the ground at `tape_s`, interpolated from `/flight/frame` |
| `agl_m` | number | m: its height above the ground at `tape_s`, interpolated from `/flight/frame` |
| `level_from`, `level_to` | integer or null | on `flicker`, `texture_change` and `vertex_change` messages with `events` > 0: under the worst flagged region, the level drawn in the previous frame and the level drawn in this one. The drape's imagery level for `texture_change`, the mesh's tile level for `vertex_change`, and for `flicker` the two identities' levels; null elsewhere |
| `role_to` | string or null | same messages: the role of the draw item now under the worst region (`exact`, `held`, `fallback`) |
| `after_cancel` | boolean or null | same messages: the resource now drawn under the worst region had an earlier generation cancelled |

- `holes` and `download_delay` are not pixel detectors of their own: they
  are the per-frame terms of the `holes` and `download_delay` figures, which
  cannot be derived from the other rows (a pixel flagged by two hole
  detectors counts once; the wait is read from the lifecycle).
- The per-frame fields (`step`, `tape_s`, `wall_s`, `frame_s`, `segment`,
  `ground_speed_mps`, `agl_m`) repeat on each detector's message of the frame.
- The cause of a visible change is read from the last four fields, not
  stored as a name: a finer level arrived (`level_to` > `level_from`), a
  coarser one came back (`level_to` < `level_from`), or another resource of
  the same level took the place; and whether it follows a cancel.
- A reader ignores a `detector` it does not know and fields it does not know.

#### The summary

The five figures in the owner's order, inside `session.mcap`, as **one MCAP
metadata record** named `tuile.bench.summary`, carried as the manifest is
(§3.3): keys `schema` (`"1"`) and `json`, the summary as one JSON object.
Written by the checker with `/anomalies`, before the manifest. Each figure is
one number plus its parts; all are computed over the frames of the flight,
holds included. `holes` (its `missing` part) and `download_delay` are
written since L8a; a figure not yet evaluated is left out and named in the
summary's `unevaluated`.

1. **`holes`**
   - Value: `screen_seconds`, Σ over frames of the `holes` row's
     `fraction × frame_s`. Unit: screen-seconds (one screen-second is the
     whole screen wrong for one second).
   - Parts: `missing`, `coarse`, `texture_late` (same unit), and `share`,
     `screen_seconds` over the flight's duration.
2. **`download_delay`**
   - Over the waits (§3.6) of resources first wanted by the present view
     (`present` in `/budget/need` when the wait began), one value per wait:
     the earliest frame any attempt of that wait was drawn `exact`, minus the
     wait's start, in seconds. A cancelled attempt followed by another is one
     wait, not two.
   - Value: `p95_s`.
   - Parts: `p50_s`, `max_s`, `never_drawn` (the count of waits with no
     exact draw at all: the view moved on, or the run ended, first), and
     `per_level`: per tile level (the key, a decimal string),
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

The summary also carries `schema` (1), `run` (`<run-id>`), `valid`,
`detector_order` (`["holes", "download_delay", "flicker", "texture_change",
"vertex_change"]`, the order of the page's strips) and, per detector of
`/anomalies`, its totals: `detectors`: {name: {`frames_flagged`, `pixels`,
`events`, `magnitude_max`}}.

**What the page reads.** The page reads a run through the worker's API
(§3.2); the worker reads the session file only, by ranged reads: the footer
and the summary section (§3.2), then the manifest and the summary records,
then the chunks that hold `/anomalies`, `/viewer/pace`, `/viewer/frame` and
`/flight/*`, found through the summary's chunk indexes. The `holes` strip
reads the `holes` rows, the `download_delay` strip the `download_delay` rows
(`magnitude`, and `events` for the count waiting), the others the detector of
their name. Pictures are read from `/video`, from a key frame forward, and
decoded by the page.

### 3.8 The scenario file

TOML, `scenario.toml`. Its digest is the first 16 hex digits of the SHA-256 of
its canonical form (keys sorted, numbers in shortest round-trip form); the
corridor digest it names is one of its keys, so a changed corridor is a changed
scenario. The waypoint syntax is `tuile-tape`'s (#494).

Read and composed by `tuile-bench scenario <file> <out-dir> --terrain-url <url>`,
which reads the ground from the terrain it is given and writes, under
`<out-dir>`, the two objects of §3.2 at their keys:
`scenarios/<name>/<digest>/{scenario.toml, tape.mcap}`. The runner uploads
that directory as it is.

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

**The flight as composed** is in the tape: `/flight/segments` and
`/flight/frame` (§3.4), written by the composer beside `/camera`, one
`/flight/frame` message per tape frame. The composer is the one place that
knows both the camera and the ground under it; the checker and the lab read
the motion from these topics, in the session the tape was flown into,
instead of deriving it again.

Composing the same file over the same ground twice gives the same tape, byte
for byte: nothing in it carries a wall time or a random id, and once the
`mcap` writer has closed the file, `tuile-tape` puts the summary section's
schema and channel records in id order and restates the footer's checksum
(the `mcap` crate in use, 0.25, lists them in a hash map's order, so a tape of
more than one channel differed from one writing to the next). A tape of one
channel is unchanged.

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
  (the encoder of `/video`, §3.4), and the black-ground scan runs there,
  off the render thread.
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
| `frame_missed` | `frames_captured < frames_drawn` (a frame refused at the bound, or handed over and not delivered), `/video` holds fewer messages than `frames_captured`, or `aux_frames < frames_drawn` |
| `readback_full` | any frame refused for want of a slot with the buffer at `readback_bytes_max` (`frames_refused > 0`) |
| `capture_slowed_render` | any frame's `capture_us` above `capture_bound_us`. The bound is a runner option, defaulting to the spread of `frame_us` over the run's hold frames (its 99th percentile minus its median): capture work smaller than the frame's own jitter cannot be what slowed it |
| `corridor_incomplete` | any request for a tile inside a layer's declared coverage that no archive holds (§3.1) |
| `encoder_failed` | the run's encoder failed, or its counts are not the capture's: `/video` is missing or does not hold every drawn frame at its index |
| `source_outside_corridor` | any request to the loopback server for a route that is not the corridor's, or any request leaving the loopback |
| `tape_unfinished` | the run ended before the tape's last pose |
| `topics_dropped` | any count of `/budget/dropped` above zero: the lifecycle would be read from a log with gaps |
| `no_hold` | the scenario has no still frames to derive the detectors' defaults from, and no option replaced them |

An invalid run is kept and shown, marked invalid. It is never counted in a
comparison.

The verdict is the manifest's `validity` (§3.3), inside the run's
`session.mcap`. A session that does not carry the manifest is not a run yet
(§3.2): it is neither valid nor invalid, and no reader shows it.

## 5. Detectors

Every threshold is a checker option (`tuile-bench check --<option>`). Its
resolved value is written to the manifest (`checker.options`, §3.3).

**Still frames** are the consecutive frame pairs inside a `hold` segment whose
camera is unchanged and whose `/aux/draws` table is identical. Their
differences are the run's own noise: the bench's floor for what counts as a
visible change. Defaults come from that noise, never from a literal. Where a
quantum of the format is the floor (one level, one code value, one aux pixel),
the quantum is the default.

| Detector | Reads | Flags an aux pixel when | Options and their defaults |
|---|---|---|---|
| `hole_missing` | `/aux/ids`, `/aux/depth`, `/camera`; `/budget/frame` `eyes.lost` as a cross-check | R = 0 and the pixel's ray from the camera meets the ellipsoid (WGS 84); a ray that misses it is sky. Magnitude: the largest flagged region's aux pixels | none: one aux pixel is the quantum |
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
computed from the lifecycle read from the session's topics (§3.6).

## 6. Comparability

**Four refusals, and three statements.** A refusal means the history server
will not serve the pair at all and answers with the reason. A statement means
it serves both sides, shows them, and says they are not differenced. Neither
is ever a banner the page invents.

| | What | Answer |
|---|---|---|
| Refusal | two reliefs | `409`, the reason |
| Refusal | two flights (scenario or digest) | `409`, the reason |
| Refusal | a half that records no session | `409`, the reason |
| Refusal | one version set against itself | `409`, the reason |
| Statement | fewer than three valid repetitions a side | shown, not differenced |
| Statement | more than one GPU class | shown, not differenced |
| Statement | read identities that disagree | shown, not differenced |

**The routes.** Everything under `/api/v1`; a path that names no route there
is a `404` that says so, never the page. A page returned with `200` where JSON
was expected makes every route that does not exist look like one that works.

| Route | Answers |
|---|---|
| `GET /latest?bound=&after=` | a page of runs across every flight, newest first, the cursor a run's key rather than a count |
| `GET /flights` | the flights in the store |
| `GET /runs/{flight}` | a flight's runs by version |
| `GET /strips/{run}` | one run's per-frame rows, by ranged reads |
| `GET /picture/{run}?frame=` | the access units that decode one drawn frame, read from the chunks the index names |
| `GET /compare?before=&after=` | two versions' figures, or a refusal |

- **A figure of nothing is written as no figure at all (defect).** The checker
  writes `null` for a detector that ran over every frame and found nothing,
  exactly as it does for one that could not run — so a flawless run and an
  unchecked one cannot be told apart from the figures, which is the one
  distinction a reader acts on. Until it writes a zero, a reader must fall back
  on `checker.unevaluated` to tell a result from an absence, and the history
  server does. It belongs fixed where it is caused.
- **One relief, always.** Two runs over different relief (`ground`, `lidar`,
  `tiles3d`) are not one comparison. It is a refusal rather than a banner: the
  server will not serve the pair, and says why.
- **A version is not compared with itself.** Picking the same version on both
  sides rendered two identical tables, headed "Before" and "New", with no word
  that there was nothing between them — which looks like a result and is not
  one. Two runs of one version differ by what the machine and the network did
  that minute, and that spread is what the repetitions already measure; naming
  it a difference would report noise as the engine's doing.
- **The film is not the other side of a comparison**; it is a half with
  nothing to read. It records no session by definition (§1), so there is no
  timeline of one to set beside a viewer run's, and the answer says that rather
  than claiming the two figures disagree.
- **Sources proved, not frozen.** Runs of one scenario digest read the same
  service, through the run's own process, and each records the identity of
  every tile it was answered with (§3.1). Two runs compare on a figure only
  where their identity sets agree; a figure that moved while the tiles moved
  is reported as that, and never as the engine's doing. A run whose identities
  are wholly another run's reads a different world and is not compared with
  it — it is shown beside it, under that banner, as two GPU classes are.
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
  - The shaped link sits **in front of** the service, so what a run measures
    is the shaped latency plus whatever the service took to answer, and that
    second part is the machine's distance to it and the service's own cache,
    not the engine. Two runs of one engine version therefore differ by more
    than the seed here, which is why a figure is read as a median over
    repetitions with its spread, and why the first tile of a level — the one
    a service answers slowest — is a figure of the deployment, not of the
    engine.
- **Repetitions.** Three runs per (scenario, mode, variant, engine version).
  Each figure is shown as its median and its spread (min–max).
  - Two versions differ on a figure only when their ranges do not overlap.
  - An invalid repetition is replaced, not dropped silently: a pair of
    versions is compared only on three valid runs each.
- **Same GPU class.** Figures compare only when `host.gpu` and `host.driver`
  match. The server still serves both sides, under the statement that a
  difference here mixes the hardware with the engine; it does not difference
  their figures.
- **Alignment by tape instant, never by frame number.**
  - On the wall clock, frame *n* of one run and frame *n* of another show
    different poses.
  - Each drawn frame records the `tape_s` it drew (`/viewer/pace`). Each side
    shows its last frame drawn at or before the instant asked for. A frame
    held longer than 2.5 times that run's median frame duration is "no frame
    at this instant", which is itself information
    (`crates/tuile-bench-history/src/align.rs`).
  - **A strip's column is the worst frame in it, never the mean.** A screen can
    be wrong for one frame in a thousand, and an average over a thousand frames
    shows that as nothing at all. A strip that has been averaged lies about
    exactly what the bench exists to find, so a column carries the maximum and
    names the frame it came from.
- **Frame-exact video.** `/video` has no B-frames and a key frame every
  `gop` drawn frames, and message *n* is drawn frame *n* (§3.4). A reader that
  shows the pictures reads them from the session by ranged reads from the key
  frame at or before the frame it wants, decodes them by message with the
  browser's video decoder, and takes the difference of the two decoded frames
  on the GPU: top = before, middle = difference, bottom = new, each run with
  its anomaly strips. **The history server does not serve the pictures yet**
  (§7): its page answers the figures and the strips, and the picture stack is
  the next thing it gains.

## 7. Lots

One pull request each, test seen red first. "Free" means no choice in this
document holds it back.

| Lot | What | Red test | Hours | Depends on | State |
|---|---|---|---|---|---|
| L0 | Budget sink: `/budget/need`, `/budget/events`, `/budget/decisions`, `/budget/draw`, `/budget/frame`; the fetcher's `/fetch/done`, `/fetch/cancels` | a headless fixture run reads back one tile's wanted → started → loaded → drawable → uploaded → drawn chain | 10 | — | on `main` (`crates/tuile-viewer/src/control/topics.rs`) |
| L0x | `/budget/exchanges` | a forced exchange reads back with its victim, its allowance before and after, and a refused one with its reason | 4 | #480 | free since #480 merged; not written |
| L1a | `tuile-tape`: optional `tuile.pace` metadata, sampling a pose by instant | an old tape round-trips byte for byte; a pose at an instant between two frames is their interpolation; a tape with no period and no caller's period is refused | 4 | — | on `main` (#496) |
| L1b | `tuile-viewer`: `Pace::Wall` / `Pace::Frame` on the app and the headless entry; `/viewer/pace` | with a refresh slower than the tape, a wall-paced run ends at the tape's duration and draws the poses of the wall instants | 5 | L1a | on `main` (#503) |
| L2 | Headless capture through the readback buffer; `/viewer/frame`, `/viewer/uploads` in the headless log; the invariant of §4 as part of the verdict | a sink made slow makes the run invalid with `readback_full`, and no frame waits | 8 | — | on `main` (#515 and its follow-ups) |
| L3 | Waypoints at a height above the ground | `crates/tuile-tape/tests/agl.rs` | — | — | on `main` (#494) |
| L4 | The capture encoded into the session's video topic: the film's hardware encoder (a software encoder where no card is present), H.264 with no B-frames, one `/video` message per captured drawn frame; messages, never an mp4 | `/video` messages equal captured frames, each at its drawn frame, key frames at the cadence of §3.4, and a decoded message is the frame drawn | 6 | L2 | written: #559 encodes every drawn frame while it is drawn; the runner writes the film into `session.mcap` as `/video` (`crates/tuile-bench-run/src/video.rs`), H.264 from the machine's hardware encoder (NVENC on Linux), or AV1 from the software one; the comparison page decodes H.264 only |
| L5 | Aux targets in the real pass: ids, depth, luma; `/aux/draws`; written as topics of `session.mcap` | on a fixture, the centre pixel's id is the draw item drawn there | 14 | L2 | not written |
| L6 | Corridor bake (GLO-30 → quantized-mesh, orthos → PMTiles) and the shaped loopback server | on loopback, the measured latency and bandwidth fall within the profile's spread | 12 | — | #517 (corridor format, shaped server), #558 (bake) |
| L7 | `tuile-bench` crate; scenario composer, the flight as composed written into the tape (`/flight/*`) and copied into the session when it is flown | a synthetic ground: the path at `agl=300` stays at 300 m ± the follow tolerance; segments that do not join are refused | 6 | L3 | composer on `main` (#509, #514); flight topics #541 |
| L8a–e | Checker, writing `/anomalies` and `tuile.bench.summary` into the session: lifecycle and `hole_missing`; `hole_coarse` and `hole_texture_late`; `flicker`; `texture_change`; `vertex_change` | each one: a synthetic session with one known hole, flicker or pop is found where it is, and a still one finds nothing | 5 × 5 | L0, L5 | L8a written: `tuile-bench-run check`, run by the runner before a run is stored (`crates/tuile-bench-run/src/check/`): `hole_missing` and `holes` from `/aux/ids` and `/camera`, `download_delay` from the waits, the summary, the completed manifest, `topics_dropped` judged; until L5 writes `/aux/ids`, a real run's hole rows are left unevaluated. L8b–e not written |
| L9 | Runner beside the headless runner; `/server/requests` into the session; manifest; validity | a local directory store receives the layout of §3.2: one `session.mcap`, complete, carrying `tuile.bench.manifest` as its data section's last record; a session without it is listed as unfinished | 8 | L1b, L2, L4, L6 | written: `tuile-bench-run run` (`crates/tuile-bench-run/src/runner.rs`) stores one finished `session.mcap` with `/server/requests` and the manifest; `topics_dropped` is left in `validity.unevaluated` for the checker (L8); the pictures are `/video` (L4) |
| L10 | Launch from CI: image built per commit, job run by federated identity | the launcher's assembled request for a commit; the batch API's dry run | 8 | L9 | launching is written: `tuile-launch-job bench` assembles the execution's environment (`crates/tuile-farm/src/launch/bench.rs`) and the image states the engine it was built from, so no launcher can claim another. Federated identity and the workflow that launches from CI are not written: a run is started by hand, by the farm's own identity |
| L11 | `integrations/bench/`: bucket, job, access policy, image build | an apply previews with no change on a second run | 6 | L9 | job and image written: `integrations/bench/Dockerfile` (the runner and `tuile-bench-job` on Vulkan, H.264 by the card's encoder), `integrations/bench/cloudbuild.yaml` (one image a commit, built in the cloud), and the job declared outside this repository (one L4 task in `europe-west1`, no retry, an hour at most). The store is a Google bucket named at deploy time, so the job needs no key of its own; the edge platform's bucket, its credentials and the access policy are still the owner's hand (§8) |
| L12 | The history server and its page | the key a run is stored under, read back by the reader; the tape-instant alignment; one bad frame in a thousand surviving the strip | 18 | L8, L11 | written: one binary (`crates/tuile-bench-history`, `tuile-bench-history`) reading the store by ranges, and the page in Leptos compiled to wasm (`crates/tuile-bench-page`). It answers the flights in the store, each version's runs with the bench's own verdict on them, the five figures as medians and spreads, and a strip per detector over the shared tape axis. **Not in it**: the three-picture stack and its difference — `/video` is read by no route yet, so the page answers "did it, and where" and not "what it looked like" |
| L13 | `lab/bench`: package and three notebooks, reading `session.mcap` only: the lifecycle waterfall per level across versions; deficit along the trajectory against speed and height above the ground; the anatomy of swaps (pop size against cause) | strict typing; a reader test on a small generated MCAP session | 8 | L8 | #614 (lab), #542 (reads `session.mcap`); waits on L8 for real anomalies |

What is left, in the order it unblocks the rest: L9 (the runner: it is what makes a run at all), L4's `/video` messages, L0x, L5, then L8a–e; L10 and L11 need the owner's accounts (§8) and come last. The table's state is kept true by the pull request that changes it.

## 8. What only the owner can do

The named services and their setup are written in `integrations/bench/` (L11);
this list says only what needs the owner's hand, once.

- Give the history server a hostname, with a certificate and something in
  front of it deciding who reaches it. **The server checks no identity**: it
  reads no header, no cookie and no token, and no answer it gives is shaped by
  who asked. Everything that decides who reaches it is in front of the
  hostname, and that is where it belongs — a bench measurement is the
  project's own and is not published, but the refusal is the deployment's and
  not this code's.
- Log the object store's command-line tool into the account that holds the
  project's domain.
- Enable the object store on that account and create the bench bucket.
- Issue two credentials limited to that bucket:
  - read and write, for the job, stored in the GPU platform's secret store
    as `tuile-bench-store-access-key-id` and
    `tuile-bench-store-secret-access-key` (§8.1); not needed while the store
    is a bucket of the job's own project, signed for by its identity;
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
- Name the tile service a run reads and, if it takes one, issue the read
  credential for it: the address is configuration given to the job, the
  credential is held in the platform's secret store and given to the job by
  reference. Neither is in this repository, and the service is not named here.
- Nothing of a source is stored by the bench, so no licence of a source needs
  confirming for it (§3.1). What was stored while the bench kept copies is
  deleted.
- Confirm that the aux planes are topics of `session.mcap` (§3.5), not a
  file of their own: read from "one file", not stated in those words.

### 8.1 What a deployment needs, piece by piece

Nothing below exists in the repository, and nothing in the repository creates
it: no bucket, credential or deployment is made by a test, a script or a CI job.
Each line says what must exist and where the repository reads it.

| Piece | What must exist | Read by | How it is given |
|---|---|---|---|
| The store | One object-store bucket holding `scenarios/`, `corridors/` and `runs/` (§3.2). **S3-compatible**: the history server speaks that and signs its own reads, so the bucket is the deployment's choice and not the repository's | the job (writes), the history server (reads), the notebooks (read) | its name, `BENCH_BUCKET` (`BENCH_STORE_BUCKET` for the history server), and an endpoint, at deploy time |
| The job's credential | Read and write on that bucket only | the runner, inside the GPU job | the GPU platform's secret store, under the name `tuile-bench-store`; never in the repository or in CI |
| The notebooks' credential | Read-only on that bucket | `lab/bench`, on a person's machine | that person's environment; never committed |
| The history server | A small stateless service: no card, no volume, no state of its own, read-only on the store. One CPU and 512 MiB is its measure; it listens on `BENCH_LISTEN` (`0.0.0.0:8080` by default) and answers `GET /healthz` with `ok` without reading the store, so a replica that cannot reach the store is still the one to ask | `crates/tuile-bench-history`, binary `tuile-bench-history`; image from `crates/tuile-bench-history/Dockerfile`, built with the repository root as its context | its store and its credential from the environment: `BENCH_STORE_ENDPOINT`, `BENCH_STORE_BUCKET`, `BENCH_STORE_REGION` (`auto` when left out), and a **read-only** `BENCH_STORE_ACCESS_KEY_ID` / `BENCH_STORE_SECRET_ACCESS_KEY` given by reference from the deployment's secret store. It refuses to start without them, rather than answer an empty listing because one was misspelt. No endpoint, bucket or hostname is in this repository |
| Its page | The page's own files, built by `crates/tuile-bench-page/build.sh`: `index.html`, `page.css`, the bindings and the wasm. The image puts them at `/srv/page` | `BENCH_PAGE_DIR`; absent, the server answers the read-only API alone | a path at deploy time. `BENCH_CACHE_RUNS` bounds how many runs' decoded rows a replica holds (256 by default) |
| Its hostname | A name in front of the service, with a certificate, declared where that host declares its own | the deployment, not this repository | a value at deploy time. The repository names no host |
| The access policy | Something in front of that hostname deciding who reaches it: the server checks no identity itself | — | the host's own. Nothing the server serves is a secret, but a run is the project's own measurement and is not published |
| The tile service | An address a run reads tiles from, and a read credential where the service takes one | the run's own process, inside the job | the address is in the corridor's own file, in the store, beside the levels and bounds of the layer it serves (§3.1); the credential is a variable the corridor names and the job's definition fills from the platform's secret store, by reference. Neither the service nor the secret is named in this repository, and no value of either reaches a log, a record or a manifest |
| The image | The runner's container image, built per commit by the GPU platform's image build service | the job | `integrations/bench/cloudbuild.yaml`, submitted with the commit and the engine version it states; the image carries them as `BENCH_COMMIT` and `BENCH_ENGINE_VERSION`, so a run cannot claim an engine it was not built from |
| CI's identity | A federated identity pool and provider for this repository, and a service identity that may build the image and start the job (L10) | the launch workflow | repository **variables**, not secrets: the identity provider, the service identity, the project |
| A spending bound | A billing budget alert on the GPU platform's project | the owner | the platform's console |

### 8.2 Use: the image, the job, a run

Three commands, in this order. None of them creates a bucket, a credential or
a policy (§8.1), and none of them reads a live tile service.

```bash
# 1. the image, one a commit, built in the cloud and never on a workstation
gcloud builds submit --config integrations/bench/cloudbuild.yaml \
  --ignore-file=integrations/bench/.gcloudignore \
  --substitutions=_IMAGE=<registry>/bench:<short commit>,_COMMIT=<40 hex>,_ENGINE_VERSION=v<version>-<12 hex>

# 2. the job definition, from the operator's environment
TUILE_GCP_PROJECT=… TUILE_BENCH_IMAGE=<registry>/bench:<short commit> \
TUILE_BENCH_SERVICE_ACCOUNT=… TUILE_BENCH_STORE=gs://<bucket> \
# The job is declared where the deployment is declared, which is not this
# repository: what is here is the image it runs and the launcher that
# starts an execution of it.

# 3. one run: the scenario and the corridor are already frozen in the store
TUILE_GCP_PROJECT=… TUILE_STORE_BUCKET=gs://<bucket> \
  tuile-launch-job bench --scenario <name>/<digest> --corridor <name>/<digest> \
    --variant ground --repetition 1
```

`--dry-run` has the service validate the request and run nothing; `--no-watch`
returns once started, and `--attach <execution>` follows one already running.
The job's last line is the key the session was stored under.

The deployment itself goes through the repository's continuous delivery once
L10 and L11 are written; until then nothing is deployed. No piece above is
needed to run the bench's tests: the worker's are run in node over a bucket in
memory, the page's against a directory (`npm run serve`).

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
- **One compression per file.** The `mcap` crate's writer applies one chunk
  compression to every chunk of a file. Zstd on the video costs CPU for
  nothing; none on the aux planes costs size. Whether the session's
  writer can choose per chunk, or the aux planes are compressed in their
  messages instead, is for L5.
- **The checker writes the session again.** An MCAP file cannot be appended
  to once closed, so adding `/anomalies`, the summary and the manifest copies
  every record of the recorded session. Its time and its disk for a session
  of several gigabytes are not measured.
- **Joins without a generation.** `/budget/draw`, `/budget/frame` and an
  evict name a resource without its generation; §3.6 takes the resident
  generation. That a resource never has two generations resident at once is
  what the budget does today; it is not asserted by a test of the lifecycle
  reader yet.
- **Byte-identical tapes rest on a fix-up of the `mcap` crate's output.** A
  tape with the flight's topics has three channels; `tuile-tape` reorders the
  summary's schema and channel records after the writer closes the file
  (§3.8). The `mcap` crate sorts them itself from 0.26; moving to it would
  make the fix-up a no-op, and is not done here.
