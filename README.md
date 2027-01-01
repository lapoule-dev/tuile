<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# Tuile

**One foundation for the geospatial 3D scene, in Rust, that runs everywhere and
draws in every way.** Tuile streams, decodes and draws a globe of terrain
draped with imagery, with OGC 3D Tiles content over it, from one core: in a
window, in a browser, on a phone, in a terminal, inside a game engine's
renderer, inside OpenUSD/Hydra, and frame-exact into a film on a laptop or a
farm of GPUs. It also keeps and serves the tiles it reads.

No render mode is the product; the foundation is. Every mode shares one
traversal, one cache, one camera model, one atmosphere and one shading, so a
feature built for one mode lands where every mode gets it.

The core (`tuile-core`) knows nothing of GPUs, sockets or runtimes and
compiles to `wasm32-unknown-unknown`. Everything that draws, fetches or stores
plugs into it through traits.

> **Status: pre-1.0.** Interfaces move. Versions are cut when a consumer needs
> one, not when an API is declared stable. Release notes are on the
> [releases page](https://github.com/lapoule-dev/tuile/releases).

## What you can do with it

The interactive viewer (desktop, phone, browser, terminal) lives in its own
repository, [`lapoule-dev/tuile-viewer`](https://github.com/lapoule-dev/tuile-viewer).

| Mode | What there is today |
|---|---|
| **Desktop** | `tuile-viewer`, an interactive globe on wgpu (Metal, Vulkan, DX12): terrain, imagery layers, 3D Tiles tilesets, sun, sky, stars and Moon, an optional procedural sea, snapshots, session recording and replay, steering by `tuile://` URLs. It packages as a macOS application. |
| **Phone** | The same application in an iPhone/iPad shell and an Android shell, with the same menu. |
| **Browser** | The same application compiled to wasm: WebGPU, or WebGL2 where there is none, with the geometry server in a Web Worker. It ships as an ES module package. |
| **Terminal** | The viewer drawn off screen and sent to the terminal as pixels or half-block cells (`tuile-terminal`). |
| **A host's renderer** | The globe drawn on the device, queue and targets of a game engine, sharing its depth (`tuile-bevy`). A host's own geometry (`tuile-overlay`) and its own GPU pass (`tuile-extension`) are drawn in the same scene. |
| **Film** | A camera path or a scene document is baked once into packs, rendered in parts in parallel, resumed where it stopped, and joined into an mp4, all in Rust (`tuile-film-produce`). H.264 or AV1; for a headset, two eyes as side-by-side stereo or MV-HEVC spatial video. |
| **OpenUSD** | A recorded camera path and a globe written as a `.usda` stage in pure Rust (`tuile-usd`), and a Hydra 2.0 plugin over a C ABI that draws the globe in any Hydra renderer (`tuile-hydra`, `integrations/hydra`). |
| **Serving** | A tile store of PMTiles archives on object storage (`tuile-tile-server`), and a read-only HTTP API over packs, camera tapes and tiles, cut into cacheable fixed-size blocks (`tuile-repository`, `tuile-pack-api`). |

Not there yet:

- The WebSocket binding of the geometry stream (glb on the wire) is designed
  in the core's protocol but not implemented.
- The film's bake and render build for wasm, but no page renders a film end to
  end yet ([`film-in-a-page.md`](docs/explorations/film-in-a-page.md)).
- A headset gets films, not live rendering.

### One scene document for every mode

A scene is a document (`tuile-scene`), written in JSON or a strict YAML
profile. It says when it is and how fast time runs, where the camera is, the
ground, the imagery and tileset layers, the sky, the air and the look. It is
validated, refused at the node that is wrong, put in canonical form and
digested, so a scene has one digest whichever notation it is written in. Its
model is also built for JavaScript (`crates/tuile-scene/web`) and Python
(`crates/tuile-scene/python`).

- The viewer opens a scene with `--scene <file>`
  ([`valley.yaml`](https://github.com/lapoule-dev/tuile-viewer/blob/main/crates/tuile-viewer/scenes/valley.yaml) is an example). What
  it cannot draw yet is refused, never dropped in silence.
- `tuile-film-produce walk.yaml` makes the film a scene describes.
- A camera can be an author's module: WebAssembly with no imports, sandboxed,
  metered and deterministic (`tuile-module`). The native viewer, the web
  viewer's `scene` option, a page's film and `tuile-film-produce` find its
  bytes by their digest, in the host's stores or at the address the scene
  gives, and run it; a module found nowhere is refused. A host built with its own extensions
  and camera implementations hands them to the film command with
  `tuile_film_native::produce_command::main_hosted`; the stock command has no
  extension.

The language and its reasons are in
[`scene-language-design.md`](docs/explorations/scene-language-design.md).

### Sources

- **Terrain** is quantized-mesh: from a tile service, from a `layer.json` over
  plain HTTP, or from a heightfield computed on the spot.
- **Imagery** is any raster tile template.
- **Map sources** are described as data in a catalogue (`tuile-catalogue`).
- **Commercial services** come through connector crates (`tuile-cesium-ion`,
  `tuile-bing`), with credentials given at run time and never committed.
- **GeoTIFF rasters** are baked into terrain and imagery layers of the tile
  store (`tuile-raster-bake`), with heights above a geoid or a national
  vertical datum made ellipsoidal (`tuile-geoid`).

## Quick start

**Just want to fly the globe?** [Try tuile](docs/try-tuile.md) explains where
the release builds for Mac, iPhone and Android are, and how to give them your
own token.

To build from source you need stable Rust at or above the `rust-version` in
[`Cargo.toml`](Cargo.toml).

```bash
cargo check --workspace
cargo test --workspace
cargo check --target wasm32-unknown-unknown -p tuile-core   # the core stays wasm
```

Fly the globe in a window over the public connectors. You need your own token
for the service behind `tuile-cesium-ion`:

```bash
CESIUM_ION_TOKEN=... cargo run --release -p tuile-wgpu-viewer --bin tuile-wgpu-viewer
CESIUM_ION_TOKEN=... cargo run --release -p tuile-wgpu-viewer --bin tuile-wgpu-viewer -- \
    --lon 6.86 --lat 45.83 --altitude 6000 --heading 120 --pitch 25
```

Drag to orbit, right-drag to pan, use the wheel to zoom. `--help` lists the
flags and the keys. To run the same viewer in a terminal:

```bash
# in a checkout of lapoule-dev/tuile-viewer
CESIUM_ION_TOKEN=... cargo run --release -p tuile-wgpu-viewer --bin tuile
```

With no token at all, a synthetic relief served on the loopback and drawn
inside a game engine's application:

```bash
cargo run --release -p tuile-heightfield-serve   # terminal 1
cargo run --release -p tuile-bevy-viewer         # terminal 2
```

In a browser, `scripts/try-viewer.sh web` in a checkout of
[`tuile-viewer`](https://github.com/lapoule-dev/tuile-viewer) builds the package and serves its example page at
`http://localhost:8091/`. It needs `wasm-bindgen-cli` at the version in that
repository's `Cargo.lock`.

To make a film from a recorded session or a scene file:

```bash
cargo run --release -p tuile-film-native --bin tuile-film-produce -- flight.mcap
```

The run store, the tile store and the sources' credentials are read from the
environment. They are listed at the head of
[`produce_command.rs`](crates/tuile-film-native/src/produce_command.rs).
To run films as one-off cloud GPU jobs, see
[`docs/22-film-jobs.md`](docs/22-film-jobs.md).

The viewer is a library. A program with its own tile service reuses the whole
application by implementing one trait, `ViewerHost`; see
[`docs/16-embedding-the-viewer.md`](docs/16-embedding-the-viewer.md).

## Workspace map

| Area | Crates |
|---|---|
| **Core** | `tuile-core` (3D Tiles parsing, screen-space-error traversal, decoding, geometry streaming) · `tuile-budget` (what is loaded, uploaded, drawn and evicted: pure and deterministic) · `tuile-b3dm`, `tuile-pnts` (the legacy 3D Tiles 1.0 containers) |
| **Globe** | `tuile-terrain` (quantized-mesh, geographic tiling, heightfields) · `tuile-planetary` (terrain × imagery as a tile tree and a loader) · `tuile-ground` (a deterministic terrain contract for simulations and renderers) · `tuile-camera` (globe camera and input controller) · `tuile-atmosphere` (sun, sky, aerial perspective) · `tuile-sea` (procedural sea) · `tuile-radiometry` (imagery tiles brought to one another's light) · `tuile-ui` (on-screen controls) |
| **Scene** | `tuile-scene` (the scene document) · `tuile-scene-web`, `tuile-scene-python` (its model for JavaScript and Python) · `tuile-module` (an author's WebAssembly module) · `tuile-extension` (a host's geometry and pass) · `tuile-overlay` (geometry a host hands a renderer) |
| **Rendering** | `tuile-wgpu` (the reference backend, native and wasm) · `tuile-bevy` (inside a game engine's application) · `tuile-hydra` (the C ABI for the Hydra plugin) · `tuile-usd` (the manifest stage as `.usda`) |
| **Viewers** | `tuile-viewer` (the application, as a library) · `tuile-web` (browser transport: `fetch`, and the stream over `postMessage`) · `tuile-terminal` · `tuile-viewer-bundle` (macOS and phone packaging) · `tuile-telemetry` (performance numbers to a collector the host chooses) |
| **Films** | `tuile-tape` (record a camera path or a session in MCAP, fly it again exactly) · `tuile-record` (a recorded session to mp4 and Parquet) · `tuile-bake` (a frame range into a pack; its core builds for wasm) · `tuile-pack` (the pack: FlatBuffers table, LZ4 payloads) · `tuile-film` (a baked film read frame by frame, no GPU, no I/O) · `tuile-film-gpu` (drawn on wgpu) · `tuile-film-render` (frames to a sink; builds for wasm) · `tuile-film-native` (the film commands, native encoders) · `tuile-film-web` (a film's artifacts in a browser's private file system, encoded by WebCodecs) · `tuile-durable`, `tuile-film-durable` (resumable production) · `tuile-farm` (object storage, parts, assembly) · `tuile-mp4` (the muxer) |
| **Sources** | `tuile-catalogue` · `tuile-geoid` · `tuile-raster`, `tuile-raster-bake` (GeoTIFF into the tile store) · `tuile-native-fetchers` (pooled HTTP client with a browser-style cache) · `tuile-storage-foyer` (memory-over-disk content store) · connectors `tuile-cesium-ion`, `tuile-bing` |
| **Storage and serving** | `tuile-tile-server` (PMTiles archives per zone and per layer, compacted in stream) · `tuile-repository` (the API as a function from request to reply) · `tuile-pack-api` (that API served by a native process) · `tuile-datasets`, `tuile-server` (a dataset catalogue: its logic with no I/O, and its storage on files and buckets) · `tuile-metrics` (the core's counters on a metrics endpoint) |
| **Benches and calibration** | `tuile-budget-sim` · `tuile-bench`, `tuile-bench-run` · `tuile-forecast-bench` · `tuile-air-calibration` · `tuile-star-catalogue` |

`examples/` holds hosts and probes (`wgpu-viewer`, `web-viewer`,
`bevy-viewer`, `heightfield-serve`, `catalog-proxy`, `orbit-probe`,
`warm-cache`, and more). `packages/` holds the web package, `integrations/` the
Hydra plugin and the images that run films and bakes, and `site/` the
project's site.

## Documentation

| Document | Contents |
|---|---|
| [`00-vision.md`](docs/00-vision.md) | Goals, non-goals, constraints |
| [`01-architecture.md`](docs/01-architecture.md) | Workspace, foundational traits, dependency rules |
| [`02-3d-tiles-primer.md`](docs/02-3d-tiles-primer.md) | The standard: what is implemented and how |
| [`03-roadmap.md`](docs/03-roadmap.md) | Milestones and acceptance criteria |
| `10`–`17` | One per crate or façade: [core](docs/10-crate-core.md), [wgpu](docs/11-crate-wgpu.md), [server](docs/12-crate-server.md), [USD](docs/13-crate-usd.md), [Hydra](docs/14-crate-hydra.md), [scene index](docs/15-usd-scene-index.md), [embedding the viewer](docs/16-embedding-the-viewer.md), [incremental hdGp](docs/17-hdgp-incremental.md) |
| `18`, `19`, `21`–`23` | [Colour harmonisation](docs/18-color-harmonization.md), [sky and atmosphere](docs/19-sky-atmosphere.md), [sun and Moon](docs/21-sky-sun-moon.md), [film jobs](docs/22-film-jobs.md), [flight bench](docs/23-flight-bench.md) |
| [`20-conventions.md`](docs/20-conventions.md) | Style, tests, CI, licences, commits |
| [`releasing.md`](docs/releasing.md) | How a release is cut |
| [`try-tuile.md`](docs/try-tuile.md) | Download the viewer, give it your token, fly |

Design explorations are in [`docs/explorations/`](docs/explorations/).
`cargo doc --no-deps --workspace` builds the API reference. The site, with that
reference under `/docs`, is built from [`site/`](site/).

## Principles

- **The core depends on no backend.** No wgpu and no axum; tokio only behind
  the optional native feature `rt-tokio`. I/O and drawing go through traits.
- **The core compiles to wasm**, on stable, widely adopted crates.
- **`f64` until rebasing.** `f32` begins at the local frame; raw Earth-centred
  coordinates never reach `f32`.
- **Ground is never black.** A coarser tile stays drawn until its replacement
  is resident: the new surface is activated before the old one goes.
- **Defined by the standard**, not by other products. Only connector crates
  name the service they connect to.

## Contributing

Read [`docs/20-conventions.md`](docs/20-conventions.md) first. Every public
trait has tests, and every parser is tested on real data. A test is written
with the behaviour it covers, then the behaviour is reverted to watch the test
fail. A branch is proven by its pull request's checks. A render is a picture:
when one is produced, it is opened and looked at.

## Licence

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option. Copyright lapoule.dev. Third-party attributions are in
[`NOTICE`](NOTICE).
