# 01 — Architecture

Status as of v0.22.0 (2027-01-01). Each part below says whether it is **shipped** (on `main`) or **planned** (designed, not built). It was checked by reading the code and the CI workflows.

## Workspace

```
tuile/
├── Cargo.toml                 # workspace: one dependency table, shared lints, rust-version 1.97
├── LICENSE-MIT / LICENSE-APACHE / NOTICE
├── CLAUDE.md
├── docs/                      # these documents; docs/explorations/ holds research notes and measurements
├── crates/
│   │   — the standard and the globe (render-agnostic)
│   ├── tuile-core/            # 3D Tiles parsing, SSE traversal, decoding, the geometry server, the protocol; re-exports the budget
│   ├── tuile-budget/          # the graphics budget: pure, deterministic decide(); at the bottom of the graph
│   ├── tuile-ground/          # the authoritative ground: pluggable frame, tiles, edits, water, batched queries
│   ├── tuile-b3dm/            # the b3dm container: parse + encode, zero I/O
│   ├── tuile-pnts/            # the pnts point-cloud tile: parse, decompression, zero I/O
│   ├── tuile-spz/             # SPZ compressed gaussian splat clouds, read into plain numbers
│   ├── tuile-terrain/         # quantized-mesh decode/encode, geographic tiling, heightfields, terrain over HTTP, elevation surveys
│   ├── tuile-simplify/        # a grid of heights as a triangulated irregular network, to a stated error
│   ├── tuile-planetary/       # terrain × imagery as one TileTree + TileLoader
│   ├── tuile-camera/          # globe camera and input controller → ViewState
│   ├── tuile-atmosphere/      # sun and Moon positions, aerial perspective, sky
│   ├── tuile-sea/             # the procedural sea: its field, waves and shader
│   ├── tuile-ui/              # on-screen controls (compass, tilt, zoom), no renderer
│   ├── tuile-overlay/         # geometry a host hands a renderer to draw in the world
│   ├── tuile-extension/       # what a host links to add its own pass over the picture: the contract
│   │   — scenes
│   ├── tuile-scene/           # the scene document: model, refusals, canonical form, digest, schema; no I/O
│   │   ├── web/               # tuile-scene-web: the model for browsers and Node (wasm-bindgen), and the npm package for JS and TS
│   │   └── python/            # tuile-scene-python: the model for Python (PyO3), and the Python package
│   ├── tuile-module/          # runs a scene's author module: WebAssembly, sandboxed, metered, deterministic
│   │   — sources, datasets and transports
│   ├── tuile-catalogue/       # map sources as data: the schema, its validation, a revalidating loader (no I/O)
│   ├── tuile-catalogue-sources/ # a catalogue's entries as a globe's sources
│   ├── tuile-geoid/           # heights above a geoid or a national datum made ellipsoidal: EGM96, offset grids fetched through the host
│   ├── tuile-datasets/        # the dataset server's logic, no I/O: the catalogue read whole and conditionally, administered
│   ├── tuile-server/          # the dataset server's storage on files and buckets (no network code)
│   ├── tuile-cesium-ion/      # connector: asset endpoints, tokens, 3D Tiles, terrain, imagery
│   ├── tuile-bing/            # connector: imagery metadata, quadkeys, tiles
│   ├── tuile-native-fetchers/ # pooled HTTP client + browser-style disk/memory cache (native)
│   ├── tuile-storage-foyer/   # memory-over-disk ContentStore (native)
│   ├── tuile-web/             # browser transport: fetch, and the protocol over postMessage
│   │   — rendering and applications
│   ├── tuile-wgpu/            # the reference wgpu backend (native, WebGPU, WebGL2)
│   ├── tuile-bevy/            # the globe in a Bevy application: tuile-wgpu's renderer and budget on Bevy's device, in its colour and depth
│   ├── tuile-viewer/          # the interactive viewer as a library: desktop, iOS, Android and web shells
│   ├── tuile-viewer-bundle/   # packages the viewer as a macOS application, and the phone resources
│   ├── tuile-terminal/        # the viewer off screen, drawn in a terminal
│   ├── tuile-hydra/           # C ABI over the geometry server, for the OpenUSD/Hydra plugin
│   ├── tuile-usd/             # a recorded camera path + a Globe prim, as a .usda manifest stage
│   │   — films: bake once, render often
│   ├── tuile-tape/            # record a camera path (MCAP) and fly it again, exactly
│   ├── tuile-bake/            # resolve a frame range into a pack
│   ├── tuile-pack/            # the pack container (FlatBuffers + LZ4)
│   ├── tuile-film/            # a baked film read frame by frame — no GPU, no I/O
│   ├── tuile-film-gpu/        # a film on wgpu: one visibility raster, the rest in compute
│   ├── tuile-film-render/     # a film's frames drawn from packs and the tile store, each handed to a sink
│   ├── tuile-film-native/     # a film rendered natively to a video file
│   ├── tuile-film-web/        # a film made in a browser, its artifacts in the origin's private file system
│   ├── tuile-durable/         # a film's steps under a durable workflow engine, resumable
│   ├── tuile-film-durable/    # the native film producer on that engine
│   ├── tuile-radiometry/      # radiometric harmonisation of imagery tiles
│   ├── tuile-mp4/             # encoded video samples into an mp4, in memory
│   │   — georeferenced rasters
│   ├── tuile-raster/          # georeferenced rasters read from GeoTIFF files, and the coordinate systems that place them (native)
│   ├── tuile-raster-bake/     # those rasters baked into quantized-mesh terrain and JPEG imagery PMTiles archives, memory bounded (native)
│   │   — storage and serving
│   ├── tuile-tile-server/     # the source-tile store: PMTiles archives per zone and layer on object storage
│   ├── tuile-repository/      # repositories over the buckets; the read API as request → reply
│   ├── tuile-pack-api/        # a native, read-only HTTP host of that API
│   ├── tuile-farm/            # a render farm's object storage: ranged reads, multipart writes, film assembly
│   │   — observation
│   ├── tuile-metrics/         # the core's counters on a Prometheus endpoint
│   ├── tuile-telemetry/       # a viewer's numbers to a configured collector (OTLP, Pyroscope)
│   ├── tuile-record/          # a recorded viewer session made readable: video and per-frame measures
│   │   — tools, benches and test support (not for publication)
│   ├── tuile-bench/ tuile-bench-run/                 # the flight bench: a scripted flight, every frame captured
│   ├── tuile-budget-sim/ tuile-budget-fixtures/      # the budget's simulator, and its tests' shared builders
│   ├── tuile-forecast-bench/ tuile-air-calibration/  # validation of the camera forecast; calibration of the air
│   └── tuile-star-catalogue/ tuile-terrain-fixtures/ tuile-tests/
├── examples/
│   ├── wgpu-viewer/           # `tuile-wgpu-viewer` (window) and `tuile` (terminal), over the public connectors (see 16-embedding-the-viewer.md)
│   ├── bevy-viewer/           # a Bevy application over tuile-bevy (native, WebGPU, WebGL2)
│   ├── heightfield-serve/     # a synthetic relief served as quantized-mesh + XYZ imagery: the token-free source
│   ├── catalog-proxy/         # holds the connector token server-side for the web page and the APK
│   ├── globe-bulk/ warm-cache/ orbit-probe/ decode-bench/   # headless harnesses
│   └── web-viewer/ web-viewer-vite/                          # pages importing the web package
├── packages/tuile-viewer/     # the ES module a page imports: the viewer in wasm, its geometry server in a worker
├── integrations/              # non-Rust: hydra/ (C++ plugin), blender/, bake/, bench/, docker/, film/ (images and job scripts)
├── fixtures/                  # test assets shared across crates (a submodule among them)
├── scripts/                   # try-viewer.sh, fetch-samples.sh, CI helpers
├── site/                      # the project site (Astro) and the API reference
└── references/                # local clones of the reference implementations — GITIGNORED, never committed
```

A crate of our own outside the workspace: **`texcomp`** (`github.com/lapoule-dev/texcomp`, pinned by tag in `Cargo.toml`), the GPU compression kernels and the CPU encoders and transcoders behind imagery compression. Some dependencies are pinned forks under lapoule-dev (`gltf`, `draco-core`, `astro`, `pmtiles`, `pyroscope`), each with its reason in the root `Cargo.toml`; the git ones stand in the way of publication to a registry (`releasing.md`).

Not built, and not scheduled today: the network binding of the geometry stream and the static 3D Tiles server (`12-crate-server.md`; `tuile-server` today is the dataset server only); a RealityKit façade (`tuile-swift`) — phones and tablets are served by the wgpu viewer's iOS and Android shells; JS bindings of the core for third-party web renderers — the browser is served by `packages/tuile-viewer` (the scene document's model does have JS and Python bindings); a Unity façade. There is still NO generic FFI façade: each façade exposes what its host consumes.

## Dependency rules (strict)

The direct dependencies that matter, development and build dependencies left out:

```
tuile-budget     → thiserror, backon, hashbrown, foldhash, smallvec (pure, deterministic: no clock,
                   no GPU, no runtime, no I/O, no other tuile crate; owns TileId)
tuile-ground     → thiserror, glam (f64), libm (pure, deterministic: no other tuile crate, no GPU,
                   no runtime, no I/O; see docs/explorations/ground-contract.md)
tuile-b3dm       → serde_json, thiserror (pure codec, zero I/O)
tuile-pnts       → serde_json, thiserror, draco-core (pure codec, zero I/O)
tuile-spz        → flate2, ruzstd, half, thiserror (pure codec, no runtime)
tuile-simplify   → nothing
tuile-overlay    → glam, bytemuck (data and arithmetic: no other tuile crate, no GPU, no I/O; the
                   ground a shape stands on is asked through its `DrawnGround` trait)
tuile-raster     → tiff, tuile-geoid; flate2, weezl and image behind `test-support` (native only)
tuile-raster-bake → tuile-raster, tuile-terrain, tuile-geoid, pmtiles, image (native only);
                   tuile-tile-server, object_store and tokio only behind the optional feature `store`
tuile-extension  → tuile-overlay, glam, bytemuck, serde, schemars, sha2; naga behind `check`, wgpu
                   behind `wgpu` (off by default: the renderers' side of a pass), specta behind `types`
tuile-geoid      → egm96 (no default features), tiff, async-trait, bytes, url, thiserror (no other
                   tuile crate; its grids fetched through the host)
tuile-core       → tuile-budget (re-exported as `budget`), tuile-overlay (its drawn surface is a
                   `DrawnGround`), tuile-b3dm, tuile-pnts, tuile-spz, serde, glam (f64), half, libm,
                   gltf, image, png, texcomp (no GPU feature), bytes, url, async-trait + futures
                   (async traits), thiserror, tracing — NO runtime; reqwest only behind the optional
                   "http" feature, tokio only behind the optional native feature "rt-tokio"
tuile-terrain    → tuile-core, tuile-simplify      (all I/O through TileFetcher)
tuile-catalogue  → tuile-core, tuile-geoid
tuile-datasets   → tuile-catalogue                 (no I/O)
tuile-server     → tuile-datasets, tuile-catalogue, object_store, tokio
tuile-planetary  → tuile-core, tuile-terrain, tuile-catalogue, tuile-bing
                                                   (generic over TerrainSource × ImageryProvider)
tuile-camera, tuile-ui, tuile-atmosphere, tuile-sea → tuile-core (renderer-agnostic; atmosphere and sea
                   carry their wgpu side behind an optional `wgpu` feature)
tuile-cesium-ion, tuile-bing → tuile-core (+ terrain, planetary); the core does not know they exist
tuile-scene      → tuile-atmosphere (its defaults, ranges and parameters), tuile-camera and
                   tuile-overlay (a view's camera, a route's and a name's shapes), tuile-extension (the
                   value types and the digest they share), tuile-core, tuile-geoid; serde, schemars,
                   yaml-rust2; specta behind the `types` feature
tuile-module     → tuile-scene (the interface a module implements), tuile-core, wasmi (the
                   interpreter: pure Rust, builds for wasm32), sha2, serde_json, thiserror
tuile-scene-web, tuile-scene-python → tuile-scene — the package's whole surface, its code and declarations written by the binding macros
tuile-wgpu       → tuile-core, tuile-atmosphere, tuile-sea, tuile-overlay, tuile-extension, wgpu,
                   texcomp ("gpu"), bytemuck
tuile-viewer     → tuile-wgpu, tuile-planetary, tuile-camera, tuile-ui, tuile-scene, tuile-module,
                   winit, the connectors' cesium-ion; native fetchers and foyer on native, tuile-web on wasm
tuile-terminal   → tuile-viewer
tuile-hydra      → tuile-core, tuile-bake, tuile-pack — a C ABI and nothing else
tuile-usd        → tuile-core, tuile-tape — writes text, links no OpenUSD
tuile-bevy       → tuile-wgpu, tuile-planetary, tuile-camera, tuile-atmosphere, bevy (render + core
                   pipeline); no shader of its own: tuile-wgpu's HostPass draws into the camera's
                   targets; on native it starts its own tokio runtime, a Bevy application having none
```

The graphics budget is its own crate, `tuile-budget`, at the bottom of the graph (decided 2026-10-31): it depends on no other tuile crate and owns the tile handle `TileId`; `tuile-core` depends on it and re-exports it whole (`tuile_core::budget`, and `TileId` from `tuile_core::source`), so every path into the budget goes through the core unchanged. Everything forbidden in the core is forbidden there too, and its own lints hold crate-wide: no iteration over a hash container, no narrowing `as`, no float arithmetic in the decision engine and its state. Its property tests, its simulation scenarios and the `decide` bench live in it; the parameter-search simulator is `tuile-budget-sim`.

Forbidden in the core: wgpu or any renderer, axum or any HTTP framework, reqwest outside its own optional `http` feature, `std::fs` in production paths (OK in tests), and tokio unconditionally. The core is async-runtime-agnostic: it exposes async traits and pure structures, and the caller supplies the execution. Under `rt-tokio` the caller supplies it as a runtime handle (`runtime::Spawn::Tokio`) on which the geometry server spawns its loads; the core never builds a runtime. On wasm the loads stay in the server's own `FuturesUnordered` (`Spawn::Inline`). On every pull request the `wasm` job builds the budget, the core and the crates that claim wasm for `wasm32-unknown-unknown`, with `-D warnings`. That proves the wasm build; nothing in CI inspects the native build's dependency graph for these rules.

### Where the code differs from a rule stated here

- **`std::fs` in the core.** `tuile_core::fetch::FsFetcher` reads `file://` URLs with blocking `std::fs` calls. It is compiled on every native build, not only in tests.
- **A clock in the server.** The traversal and the budget read no clock. The `GeometryServer` around them holds one: the standard monotonic clock on native by default, replaceable by the host (`with_clock`).
- **Threads in the core.** `offload::ThreadPool` is a `std::thread` pool the core provides. It is not an async runtime, and a host may supply another `Offload`.
- **Lints.** The workspace denies `unsafe` code and warns on `unwrap` and `panic` (errors in CI). Modules that need it (FFI among them) allow `unsafe` locally; `tuile-bake`, `tuile-hydra` and `tuile-pack` declare their own lint tables that allow it; `tuile-atmosphere` and `tuile-tape` declare no lint table, so the workspace lints do not apply to them.

## The foundational traits (shipped)

The signatures below are abridged; rustdoc is the authority.

```rust
/// Abstract I/O: the core does not know where the bytes come from.
/// Impls include: NativeHttp (tuile-native-fetchers), WebFetcher (tuile-web), FsFetcher
/// (core, native: tests, local files), HttpFetcher (core, "http" feature), IonTileFetcher.
pub trait TileFetcher: Send + Sync {
    async fn fetch(&self, url: &Url) -> Result<Bytes, FetchError>;
    async fn fetch_cacheable(&self, url: &Url) -> Result<Fetched<Bytes>, FetchError>; // + freshness
    async fn fetch_range(&self, url: &Url, range: Range<u64>) -> Result<Bytes, FetchError>;
}

/// A byte cache a loader consults before fetching — a cache, not a database:
/// any get may miss, every value can be recomputed. Impls: memory over disk
/// (tuile-storage-foyer), the tile store's archives (tuile-tile-server), a
/// browser's private file system (tuile-film-web).
pub trait ContentStore: Send + Sync {
    async fn get(&self, key: &str) -> Option<Bytes>;
    async fn put(&self, key: &str, value: Bytes, ttl: Option<Duration>);
    /* get_stale, stamp, holds, stored … */
}

/// The tile hierarchy as the traversal sees it: pure, synchronous.
/// Impls: Tileset and TilesetTree (3D Tiles), TerrainTree (the quadtree), CompositeTileTree.
pub trait TileTree: Send + Sync {
    fn roots(&self) -> Vec<TileId>;
    fn children(&self, id: TileId) -> Vec<TileId>;
    fn properties(&self, id: TileId) -> TileProperties;
    /* parent, occluder … */
}

/// Loads and decodes a tile, and composes its imagery drapes. Async, off the frame.
/// Impls: TilesetLoader (3D Tiles), PlanetaryLoader (terrain × imagery), CompositeLoader.
pub trait TileLoader: Send + Sync {
    async fn load(&self, id: TileId) -> Result<Loaded, LoadError>;
    async fn load_drape(&self, id: TileId, layer: LayerId, level: u32) -> Result<DrapeContent, LoadError>;
    /* drapes, holds, warm_up … */
}

/// Raster imagery: z/x/y → bytes and decoded texture, per tiling scheme.
pub trait ImageryProvider: Send + Sync { /* … */ }

/// How high the ground stands under a point, for a camera that must not enter it.
pub trait GroundHeight: Send + Sync {
    fn height_at(&self, lon: f64, lat: f64) -> Option<f64>;
}

/// Where blocking work (decode, reprojection, CPU encode) runs: Inline, a ThreadPool,
/// or — in a browser — decode workers reached with bytes (`Portable`, `Remote`).
pub trait Offload: Send + Sync { fn submit(&self, job: Job); /* remote … */ }
```

Two traits of the original plan were not built in that form. `PrepareRenderResources` became the backend's own business: `tuile-wgpu` turns delivered content into GPU resources (`prepare` → `PreparedTile`) and tells the server what it holds through the protocol (`Ack { resource, gen, bytes }`), which is the contract every backend shares. `TileCache` became `ContentStore` (string keys, the origin's TTL, best-effort writes).

wasm note: the async traits drop their `Send` bound on wasm32 (`async_trait(?Send)` under `cfg(target_arch = "wasm32")`).

## The geometry server: a trait first, a network server second

The executable heart of the project is a **geometry server**: traversal + graphics budget + fetch + decode. It is **not a network server** — it is a logical object (`runtime::GeometryServer`). The streaming mode is defined **at the protocol level, as a core trait**; transports are implementations of it.

```rust
/// THE project seam. The streaming protocol, independent of any transport.
pub trait GeometryStream: Send {
    fn send(&self, msg: ClientMessage) -> Result<(), StreamError>;   // non-blocking
    fn poll_message(&mut self, cx: &mut Context<'_>) -> Poll<Option<ServerMessage>>;
}

// ClientMessage: ViewerState { views, generation } | Ack { resource, gen, bytes }
//                | Discarded { resource, gen } | Compressed { resource, gen, bytes } | Pressure
//                | Thermal | Retarget { total_bytes } | ImageryFade | ReleaseBeyond { bytes }
//                | Ahead { views, reach, model } | Specify | Fallbacks | Reserve | ReserveFrame | Draws
// ServerMessage: Select { draw, plan, ancestry, stats, hard_limit, frame_ready, converged,
//                         loading, failing, lost, bare, generation }
//                | Content { resource, gen, class, ancestry, content } | Cancel | Evict
//                | Compress { resources } | Error | Priming

/// The content of a tile, in its two forms.
pub enum TileContent {
    Raw { format: ContentFormat, bytes: Bytes }, // glb/b3dm/pnts — the form meant to cross wires
    Decoded(DecodedTileContent),                 // the form a renderer consumes
}
```

The server decides and the consumer executes. `Select` carries the draw set — built from acknowledged resources only, so drawable by construction — and the upload plan in priority order; the consumer uploads within its frame's deadline, acknowledges each upload with the bytes it really holds, and releases what `Evict` names after the draw that stops using it. A tile's mesh and each of its imagery drapes are separate resources (`ResourceContent::Mesh` / `Drape`), so imagery changes without resending geometry. A drape's procedural sea is a resource of its own too, derived rather than fetched: `ResourceContent::Sea` carries only the order, the consumer derives the sea on its GPU and acknowledges its bytes, and wears it where the draw set says; a consumer that draws no sea says so (`ClientMessage::Draws`) and is sent none.

Bindings, one protocol:

1. **`InProcessStream` — shipped.** The `GeometryServer` runs in the consumer's process; messages cross a channel pair, nothing is serialised. Consumers: the native viewer, the film bake, the headless harnesses, `tuile-hydra`.
2. **The worker binding — shipped.** In a browser the geometry server runs in a Web Worker, and each message crosses `postMessage` as one transferred buffer (`tuile-web::wire`, a private format between two halves of the same wasm module, read back into the same types). Consumer: the web viewer.
3. **Static HTTP pull — shipped, without a type of its own.** A `GeometryServer` on the consumer's side over an HTTP `TileFetcher` reading static files is the "static mode" seen from the consumer; it is how the interactive viewers read terrain, imagery and tilesets over the network today. The `HttpPullStream` type of the original plan was never needed.
4. **`WsStream` — planned.** A remote `GeometryServer` per session in a network middleware (planned in `tuile-server`), geometry on the wire as glb, decoded on the client by the core's `content::decode`. Not built; its transport is an open decision (D-T1, `12-crate-server.md`).

**Where the `GeometryServer` runs** (decided 2026-10-19, `explorations/graphics-budget-architecture.md` D-A5). It owns the graphics budget, and runs where that budget's inputs are. On an interactive device — desktop, phone, headset, browser — it runs locally (`InProcessStream`, or a Web Worker on the web): memory pressure must act at once, the local store's presence index is synchronous, and a head-rate rotation cannot wait a round trip. For a consumer that declares its budget — a render node, a farm, a consumer that cannot link the core — it would run in a server session (planned), its budget fed by the declared memory and the consumer's `Ack` bytes.

A renderer written against `GeometryStream` works over every binding without modification. Invariant: a geometry stream that travels over a network carries standard formats (glb, quantized-mesh, image tiles); `DecodedTileContent` exists only in the consumer's memory. (The invariant is about the stream: the film path reads packs, its own format, from object storage.)

## Data flow (geometry server, in-process binding)

```
ViewerState (one ViewState per view: pose, projection, viewport)
   │
   ▼
Traversal (tuile-core) ── SSE per tile, frustum culling, REPLACE/ADD, hold-until-ready,
   │                       the ancestor chain and the pinned coarse floor
   ▼
Budget::decide (tuile-budget)     ── pure and deterministic: what to load, cancel, deliver,
   │                                   draw and evict, per memory class, under the hard limits
   ├──► TileLoader::load / load_drape ──► TileFetcher (+ ContentStore) ──► decode off the frame (Offload)
   ├──► Content { resource, … }  ──► the consumer uploads in plan order, within its frame deadline ──► Ack { bytes }
   ├──► Select { draw, plan, … } ──► the consumer draws (new before old: never a gap)
   └──► Evict                    ──► the consumer releases after the draw that stops using it
```

Traversal and budget are pure functions of their inputs (tree, views, residency, arrivals, platform signals) — no I/O, no clock inside. That is what makes them testable, portable and replayable (`core::determinism`, and the budget's simulation). The simulation runs in the `budget-sim` job on every push to `main`, after the merge, and on demand; never on a pull request.

## Imagery formats: the consumer's choice (shipped)

`core::texels` is the seam between decoded imagery and the GPU. A texture's texels are `Texels::Rgba8` or `Texels::Blocks` (BC7 or ASTC 4×4, with mips), and the format it will be held in is recorded on the texture, so the budget charges what will really be resident. **Compression is the consumer's choice and is off by default** (`ImageryCompression::Off`, byte-identical to the uncompressed path). A consumer that opts in describes its adapter with `GpuTextureCaps` (no graphics-API type) and resolves an `ImageryPlan`: GPU encode at upload (`tuile-wgpu`, with texcomp's kernels), CPU encode (the web viewer's decode workers when the page has no GPU encoder), or transcode of imagery stored as KTX2 (`core::stored`). An encode that cannot be done uploads RGBA8 instead — the ground is never left untextured. Batch renders (bake, film) stay RGBA8. With compression on, the budget also orders drapes already on screen to be compressed in place (`ServerMessage::Compress`), in the frame's spare encode time, and accounts transient memory and encode work; where that programme stands is in `explorations/graphics-budget-roadmap.md` (CB1–CB10).

## Host embedding (shipped)

- **A frame the host owns** — `tuile_wgpu::HostPass`: an engine hands tuile its device, colour target, depth buffer and encoder; tuile records its pass and submits, presents and clears nothing it was not asked to. Any sample count, forward or reverse-Z, with or without a stencil (a companion depth-stencil when the host's depth has none). The viewer's own frames go through the same pass. `tuile-bevy` is built on it, and answers ground heights and picking for its host.
- **The viewer as a library** — `tuile_viewer::ViewerHost` says where a session's terrain and imagery come from (`16-embedding-the-viewer.md`); `frame_host` lets an application place the camera every frame and read the ground under it.

## Data flow (server) — planned

```
HTTP Request ──► Router
   ├── GET /tilesets/{id}/tileset.json     ──► Storage → (core validation) → response
   ├── GET /tilesets/{id}/{path...}.glb    ──► ContentStore.get ? otherwise Storage → put → response
Headers : ETag (content hash), Cache-Control: public, max-age=31536000, immutable
          (tiles are immutable by construction ; tileset.json less so : short max-age)
```

No 3D Tiles server is built. What serves today is the film and tile-store API of `tuile-repository` (request → reply, hosted by `tuile-pack-api`), the `heightfield-serve` example and the catalog proxy — see `12-crate-server.md`.

## Geospatial precision (absolute rule)

3D Tiles coordinates are in **ECEF EPSG:4978** (meters from the center of the Earth, order of magnitude 6.4e6). In f32, precision at this magnitude is ~0.5 m → guaranteed visual jitter.

Protocol:
1. All upstream computation (bounding volumes, cumulative transforms, SSE) in **f64** (`glam::DVec3`, `DMat4`).
2. Choose a **local origin** (center of the root bounding volume, or re-anchored near the camera).
3. `local = ecef - origin` in f64, THEN cast to f32 for the GPU.
4. The GPU view matrix is built relative to the same origin ("relative-to-center").
