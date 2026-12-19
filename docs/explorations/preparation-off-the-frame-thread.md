<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# Preparing tiles off the frame's thread

Status: **proposed, 2026-12-08**, no code. For Laurent's review.

This note asks one question: should the work that turns a delivered tile into
something drawable leave the thread that draws? It records what that thread
does today, what it costs on two phones, three ways to move it, and what each
would be worth. Nothing here is implemented.

## The problem

A native host runs `ContentPump::advance`, then `ContentPump::resolve`, then
its draw, on one thread. The decision (traversal, budget, fetch, decode) is
already elsewhere: it lives behind `GeometryStream`, on the server task and
the `tuile-decode` threads. What is left on the frame's thread is everything
between "a delivery arrived" and "it is on the GPU, stitched to its
neighbours".

On a phone that pans, that share is the difference between holding the
display's rate and missing it. On a Pixel 2 a frame costs 18 to 22 ms while
panning, of which 5 to 8 ms is `advance`. Without it the frame would fit in
the 16.7 ms of a 60 Hz display.

## What the frame's thread does today

In `crates/tuile-wgpu/src/pump.rs`, every frame:

| Step | What it does | Kind of work |
|---|---|---|
| `drain` | applies the stream's messages (select, content, cancel, evict) | bookkeeping |
| `flush_uploads` | submits a batch a previous pump left | GPU submit |
| `upload` → `Chains::build_now` | builds this frame's missing mip chains across scoped threads, **and waits for them** | CPU, blocking |
| `upload` → `upload_one` → `prepare_in` | normals when missing, vertex interleave, `Edges::of`, placement tables | CPU |
| same | `create_buffer`, `create_texture`, `create_bind_group`, one write per mip level | GPU calls |
| `restitch` | when the drawn set changed: `stitch::plan`, then per tile `stitch::drawn_mesh` and `mesh_vertices` | CPU |
| same | new or rewritten vertex and index buffers, the strips rows | GPU calls |
| `restitch` (morphing) | `seam_distance`, one 16-byte write per moving tile | CPU, small |
| `resolve` | fade weights, `dress_fading_in` (new uniform buffers and bind groups when the dressing changed), `rebase_in`, the frame's submit | CPU and GPU calls |

What already runs elsewhere: the mip chains of the 64 deliveries queued behind
this frame's (`Chains::ahead`, one or two `tuile mip chains` threads), and
everything upstream of the stream.

What bounds a frame's share: `FrameDeadline`, in bytes. Its `time` field is
only used to derive the bytes; it is not a wall-clock cutoff. Nothing bounds
`restitch`: when the drawn set changes, every affected tile is re-cut in that
frame.

## Measured impact

### Machines and builds

- **Pixel 2** (2017, Snapdragon 835, Adreno 540, Android 11, 1080 × 1920 at
  60 Hz). OpenGL ES 3.2 through wgpu 30. Render scale 0.65, detail reduced,
  no sea. Engine at `a8d80824` plus the three lots proposed in #531, #532 and
  #533.
- **Galaxy S23** (Snapdragon 8 Gen 2, Adreno 740, 1080 × 2340, display at
  60 Hz). Vulkan. Full resolution, sea on. Same engine.
- Host: an Android application that calls `advance`, `resolve` and its draw
  from the main thread, once per display frame. Release build.
- The phones were not temperature-controlled, and runs were taken one after
  another on the same day. Figures are from the engine's own per-frame timers
  (3 s windows) and from `simpleperf` with off-CPU time, main thread only.

### Pixel 2, panning the map

| Run | Frames/s | Frame | `advance` | Draw | Tiles drawn |
|---|---|---|---|---|---|
| A | 44.5 | 18.1 ms | 5.0 ms | 10.4 ms | 30 |
| A, second pan | 44.4 | 18.4 ms | 5.7 ms | 9.8 ms | 30 |
| B | 37.7 | 21.6 ms | 8.2 ms | 9.8 ms | 36 |
| B, second pan | 38.9 | 21.7 ms | 8.2 ms | 9.5 ms | 39 |
| At rest | 51.0 | 17.1 ms | 0.4 ms | 14.8 ms (waits for the display) | 27 |

Reading:

- **`advance` is 28 to 38 % of a panning frame**, and it is the part that
  grows with the number of tiles on screen (5.0 ms at 30 tiles, 8.2 ms at 36
  to 39).
- **Without `advance` the panning frame is 13.1 to 13.5 ms**, under the
  16.7 ms of the display. Today 30 to 48 % of panning frames miss a display
  frame.
- At rest `advance` is nothing: this proposal changes nothing for a still map.

Where the main thread's time goes while panning (share of the thread, one
profile, taken before lot #533):

| Share | What |
|---|---|
| 61 % | the engine's frame, all of it |
| 21 % | of which `advance` |
| 9.4 % | — `Chains::build_now`, mostly waiting for its scoped threads |
| 7.2 % | — `flush_uploads`, a submit |
| 16.5 % | GL `Queue::submit`, the frame's and the leftover batch's |
| 12.1 % | `Surface::present` (`eglSwapBuffers`) |
| 13.2 % | the host's own UI, blocked on its render thread |

The sub-steps of `advance` overlap with the submit line, so the rows do not
add up; the profile says which calls are on the thread, not a partition.

### Galaxy S23, hands off after launch

| Seconds after launch | Frames/s | `advance` | Draw | Tiles drawn |
|---|---|---|---|---|
| 0–10 | 32–34 | 8.7–9.2 ms | 7.4–12.2 ms | 33–34 |
| 10–20 | 48–59 | 0.3–4.7 ms | 6.8–11.2 ms | 52–58 |
| 30–90 | 26–39 | 0.4–1.4 ms | 23–33 ms | 60–76 |

Reading:

- **While the scene loads, `advance` costs as much on the S23 as on the
  Pixel 2** (about 9 ms): this is CPU and driver work, which a faster GPU does
  not shorten.
- Once loaded, the S23 is bound by its draw, not by `advance`. This proposal
  would not help that phase.

### What was not measured

- **The split of `advance` between CPU work and GPU calls.** The engine has
  `upload_wall_micros` and `stitch_seconds`; neither separates `prepare_in`'s
  CPU from its `create_*` and write calls. This is the figure that decides
  between the options below, and it is step 0.
- iOS (Metal), desktop, and wasm.
- A fling, where the drawn set changes fastest and `restitch` should weigh
  most.
- Frame-time percentiles under a controlled scene: the tile counts above
  differ between runs because the pans were not scripted to the pixel.

## Invariants any change must keep

- **A frame is one submit** (`a_frame_of_uploads_is_one_submit_through_reused_staging`).
- A step's draw set is applied before its evictions, and what is evicted is
  freed after the draw that stops using it.
- A tile that arrives this frame is prepared about this frame's render origin.
- `resolve` returns `Drawn<'_>`, borrows of the pump's `PreparedTile`s, used
  at once by the draw. `PreparedTile` and `PreparedDrape` hold `Cell`s and are
  not `Sync`.
- wasm has no threads here: every path must still run inline.
- On OpenGL ES there is one context. GL calls from a second thread do not
  overlap the frame's; they queue behind the same lock.

## Options

### A. Deliveries arrive ready to copy

Move the CPU half of `prepare_in` to where decoding already happens: normals,
vertex interleave, `Edges::of` and the mip chain become part of the content a
delivery carries, built on the `Offload` pool. The frame's thread keeps only
object creation and copies.

- Follows what the engine already does for mip chains (`Chains::ahead`) and
  what `docs/01-architecture.md` already says of decoding ("off the frame").
- No shared state: content crosses the stream by value, as today.
- Keeps every invariant. On wasm the same code runs inline.
- Removes the blocking wait of `Chains::build_now` when a chain is not ready,
  if a delivery is only offered to a frame once its chain exists.
- Does nothing for `restitch`, which depends on the drawn set, not on one
  delivery.

### B. Stitches planned ahead, applied when ready

`stitch::plan` and the per-tile `stitch::drawn_mesh` need only the cells and
edges of the drawn set and each tile's CPU source. A worker can compute the
re-cut meshes for a draw set as soon as `Select` names it; the frame's thread
then only writes buffers.

- Needs a rule for the frames between a new draw set and its stitches being
  ready: draw the previous set one more frame, or draw the new one with the
  previous seams. The landing morph already covers a tile that arrives late;
  whether it covers this case is to be shown.
- The CPU sources (`PreparedTile.source`) would be shared with the worker:
  `Arc` them, or keep them on the worker's side.
- A cheaper first form of the same idea, with no thread: **bound `restitch`
  per frame**, by count or by time, and carry the rest to the next frame.

### C. A preparation thread that owns GPU creation

A second thread runs `upload` and `restitch` whole, GPU calls included, and
hands the frame a finished set to draw.

- On Vulkan and Metal, `Device` and `Queue` are `Send + Sync`: buffers and
  textures can be created and filled off the frame's thread.
- Breaks "one submit" as written, or needs a second encoder handed over
  before the frame's submit.
- Needs the pump split in two halves with a handover of `PreparedTile`s, the
  draw set, ancestry and evictions, and an answer for the render origin moving
  between preparation and draw.
- **On OpenGL ES it gains little**: the calls queue behind the context's lock.
  That is the backend of the phone measured above.
- The largest change of the three, and the one that touches every host.

## Expected gain, and how sure it is

| Option | What leaves the frame's thread | Pixel 2 panning, estimate | Confidence |
|---|---|---|---|
| A | CPU of `prepare_in`, the wait in `build_now` | 2 to 4 ms of the 5 to 8 | low until step 0 gives the CPU/GPU split |
| B, bounded form | `restitch` spread over frames | removes the worst frames, not the mean | medium |
| B, worker form | `stitch::plan` and re-cuts | 1 to 3 ms on frames where the set changes | low |
| C | all of `advance` on Vulkan and Metal | up to the full 5 to 8 ms; near nothing on GL | medium on Vulkan, high that GL gains little |

The estimates for A and B are read from one profile's shares and are not
measurements of the options. They say where to look, not what will be found.

If `advance` left the frame entirely, the Pixel 2's panning frame would be
about 13.3 ms and the display's 60 frames a second would be within reach.
Options A and B together are a part of that, of unknown size today.

## Proposed order

0. **Instruments.** Split `upload_wall_micros` into prepare-CPU, GPU calls,
   chain wait and submit; time `stitch::plan` and the re-cuts apart from their
   writes. Record a baseline on one desktop and one phone, as
   `geometry-loop-baseline.md` did for the server loop. No behaviour changes.
1. **A**, if step 0 shows the CPU share is worth it.
2. **B, bounded form**, judged on worst-frame time during a scripted fling.
3. **B, worker form**, if the bounded form leaves seams visibly late.
4. **C** only if 1 to 3 leave a phone on Vulkan short, and with a decision on
   the one-submit invariant first.

## Questions for review

- Is "a frame is one submit" a property to keep at any price, or a means to
  an end (one fence, one staging recall) that a handed-over encoder would also
  serve?
- Is a draw set that is stitched one frame late acceptable, given the landing
  morph?
- Should `FrameDeadline.time` become a real wall-clock bound for the frame's
  thread, covering stitches as well as bytes?
- Where should prepared-but-not-uploaded content be charged in the budget:
  it holds more CPU memory per queued delivery than today.
