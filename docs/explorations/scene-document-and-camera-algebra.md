<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# A scene as a document, and the camera as an algebra

A proposal. Nothing here is implemented, and nothing here is decided.

## The aim

One document describes a scene: where its tiles come from, what is drawn over
them, how the sky is lit, where the camera goes and at what pace. Every host
plays the same document: a desktop or handheld viewer, a browser page, a game
engine, a film render, a terminal. An author writes it by hand, with a
program, or through a model that writes programs.

Two consequences shape everything below.

- **The document is data, never code.** A handheld store forbids downloaded
  code, and a document shared by a stranger must not run anything. Loops,
  arithmetic on tracks and trial and error belong to the author's program,
  which *emits* the document.
- **The document states intents, never volumes.** It says what to look at and
  how well; the graphics budget of each device decides what is loaded.

## What already exists

The engine already has several partial vocabularies. Each covers one part of a
scene and one host.

| surface | where | what it expresses | form |
|---|---|---|---|
| steering commands | `tuile-viewer` `steer` | goto, north, imagery layer, tileset on or off, scene clock, budget specification, display switches | URLs, one `Command` enum |
| configuration file | `tuile-viewer` `config_file` | terrain asset, imagery layers by asset or by URL template, a substitute layer for far tiles | TOML |
| host contract | `ViewerHost`, `tuile_planetary::Sources` | terrain and imagery **by asset number**, tilesets, credits | Rust traits |
| glide | `tuile-viewer` `app/flight` | a flight between two views, a pure function of a clock | Rust |
| tape | `tuile-tape` | a camera path recorded frame by frame, with clocks and sky | MCAP |
| film | `tuile-film`, `tuile-pack` | camera, look and what enters each frame, pre-baked | pack |
| manifest stage | `tuile-usd` | a recorded camera path and a globe prim | `.usda` text |
| camera paths | `tuile_camera::path` | smoothing, clearance envelope, leash, bounded pursuit, a follow camera | functions over slices |

What is missing is the layer above them: one model that names a scene whole,
and a camera that is described rather than driven.

## Part 1: the camera

### As it is

`tuile-camera` holds four things that do not know each other.

- `GlobeCamera`: a pose as eye, direction and up, in ECEF f64.
- `predict::Pose`: the same pose as latitude, longitude, height, heading and
  pitch, used by the motion model.
- `CameraController`: gestures, inertia, the altitude floor, and `drive` /
  `release` / `jump_to` for a host that owns the camera.
- `path`: functions over series sampled at a constant period. They are exact
  and well tested (rate independence, no delay, no overshoot), and they are a
  toolbox: the caller samples, calls them in the right order, and keeps the
  eye out of the ground itself, because `follow_camera` does not know the
  ground.

A host that wants a planned camera therefore writes its own planner on top:
its own notion of a shot, of a phase, of a keyframe, its own lift, its own
measures of comfort. The viewer has three such planners side by side (the
glide, the tape replay, the driven camera of the control API).

### The proposal: signals

One type carries the whole algebra: a **signal**, a value as a function of
time over an interval.

```rust
/// An expression: data, serialisable, with a digest.
pub enum Signal<T> { /* leaves and operators below */ }

/// What an expression becomes once sampled at a period and solved.
pub struct Sampled<T> { /* t0, dt, values */ }

impl<T: Value> Signal<T> {
    pub fn compile(&self, cx: &Context, dt: f64) -> Result<Sampled<T>, Refusal>;
}
impl<T: Value> Sampled<T> {
    pub fn at(&self, t: f64) -> T;
}
```

`T` is one of four value types: `Scalar` (f64), `Angle` (a heading, wrapped,
interpolated the short way), `Point` (ECEF f64) and `Pose`. Compilation exists
because the smoother runs forward then backward over the whole series: a
signal cannot be evaluated one instant at a time.

`Context` carries what an expression may refer to by name and cannot contain:
the series (a track, a route), the ground (`GroundHeight`), the viewport.

**Leaves.** `constant(v)`, `keys([(t, v)…], ease)`, `series(name)`,
`place(lat, lon, height)`.

**Operators.** Most are the existing functions of `path`, lifted.

| operator | on | today |
|---|---|---|
| `smooth(τ)` | Scalar, Point | `smooth_series`, `smooth_path` |
| `envelope(τ)` | Scalar | `envelope` |
| `leash(subject, max_m)` | Point | `leash_path` |
| `pursue(max_rate, max_accel)` | Angle | `pursue` |
| `bearing(from, to)` | Point × Point → Angle | `bearing` |
| `centre(series)`, `diagonal(series)` | → constant | `route_centre`, `route_diagonal` |
| `follow(subject, heading, pitch, distance)` | → Pose | `follow_camera` |
| `look_at(eye, target)` | → Pose | `GlobeCamera::look_at` |
| `clear(ground, clearance_m, τ)` | Pose | `lift_above_ground`, then `envelope` |
| `shift(dt)`, `velocity()`, `+`, `×`, `lerp`, `clamp` | all | to write |
| `then(next)`, `blend(a, b, over, ease)` | Pose | to write |
| `retime(clock)` | all | to write |

`retime` is the pace. `clock` is a non-decreasing scalar signal: scene time for
each instant of the film. Slowing down over a climb is a clock, and the camera
expression does not change.

**Laws.** Each is a property test, and several already hold in `path`.

1. Compiling at `dt` and at `dt / 2` gives the same values at shared instants.
2. `smooth` neither delays nor advances a steady motion, and never overshoots.
3. `envelope(x) ≥ x` everywhere.
4. `leash` never leaves the subject by more than its bound.
5. `pursue` stays within its rate and its acceleration.
6. `clear` never puts the eye under `ground + clearance`, and never lowers it.
7. `then` is associative; `blend` is exactly `a` at its start and `b` at its end.
8. `retime` by the identity changes nothing; two `retime` compose.
9. The same expression and the same context give the same bits on every
   target, wasm included.

**Measures.** A compiled pose signal is differentiated to give yaw rate, yaw
jerk, tilt rate, and the sweep of the scene in degrees a second. A host states
a budget for them and reads a verdict before any frame is drawn.

### The refactoring, in steps

Each step is a pull request, with its tests seen red first.

1. **`Angle` and one `Pose`.** A wrapped angle type. `predict::Pose` moves to
   the crate's root and gains roll and field of view; `GlobeCamera` converts
   to and from it. The document and every interpolation use `Pose`; renderers
   keep `GlobeCamera`.
2. **`signal` over scalars, angles and points.** `Sampled`, the leaves, and
   the operators that lift `path`. `path` stays as the numeric kernel and is
   not rewritten. Laws 1 to 5 and 9.
3. **Pose signals.** `follow`, `look_at`, `clear`, `then`, `blend`, `retime`.
   `blend` interpolates about the subject and along the great circle, never
   along the chord. Laws 6 to 8.
4. **The expression as data.** serde on `Signal`, a digest, refusals that name
   the node and the bound it broke.
5. **The controller plays a signal.** `CameraController::play(sampled, clock)`
   and `yield_to_gestures()`, built on `drive` and `release`. A person takes
   the camera; the signal takes it back with a blend from where it was left.
6. **The viewer's three planners become signals.** The glide is `keys` on a
   great circle with a climb; a tape replay is `series` of poses; the driven
   camera is `play`. Their recorded goldens must not move.
7. **Measures.** Derivatives of a compiled pose signal and the budget they are
   judged against.

## Part 2: the rest of the scene

A scene document has six parts. For each: what exists, what the document
would say, and what cannot be said.

### Sources

Exists: layers by asset number through `Sources`, and by URL template in the
configuration file.

The document names sources and says which protocol each speaks:

```yaml
sources:
  relief:   { kind: quantized-mesh, url: "https://tiles.example/terrain" }
  aerial:   { kind: xyz, template: "https://tiles.example/aerial/{z}/{x}/{y}.webp",
              levels: [0, 19], attribution: "© Example" }
  archive:  { kind: pmtiles, url: "https://store.example/zone.pmtiles" }
  city:     { kind: tileset, url: "https://tiles.example/city/tileset.json" }
  mine:     { kind: host, name: "club-heatmap" }
```

A **custom source** is declared in one of two ways, and never as code inside
the document: an endpoint that speaks a protocol the engine knows (the plug-in
is a server), or a provider the host registered under a name (`kind: host`).
A host that does not know the name refuses the scene and says so.

Credentials are never in the document. A source may name a credential; the
host resolves it with the rights of whoever is watching.

### Ground and imagery

Exists: one terrain per session, imagery layers switched by key, a substitute
layer for far tiles with a gap and a hysteresis.

```yaml
ground:  { terrain: relief }
imagery: [ { source: aerial, far: { source: aerial-coarse, gap: 4 } } ]
```

Open: more than one imagery layer drawn at once, with an opacity and an order.

### Tilesets

Exists: 3D Tiles tilesets drawn over the globe, switched on and off, sharing
the globe's graphics budget.

```yaml
tilesets: [ { source: city, detail: 1.0 } ]
```

A document can only ask for what the decoder supports. The compatibility gaps
of the last audit (mesh compression, implicit tiling, point clouds, instanced
models) bound this part, and that audit needs redoing before this is planned.

### Layers

Exists: imagery layers switched by key; tilesets switched on and off; overlay
meshes drawn in the order given. Three notions of "what is shown", unrelated.

The document has one. **Everything drawn belongs to a named layer**, and a
scene is their ordered list.

```yaml
layers:
  - { name: aerial,  imagery: aerial, far: { source: aerial-coarse, gap: 4 } }
  - { name: city,    tileset: city, detail: 1.0 }
  - { name: flight,  overlay: [ … ] }
  - { name: task,    overlay: [ … ], opacity: { keys: [[40, 0], [42, 1]] } }
  - { name: hud,     overlay: [ … ], space: screen }
```

A layer has a kind (`imagery`, `tileset`, `overlay`), its place in the order,
and two properties that are **signals**: `opacity` and `visible`. A layer
fading in at the fortieth second is the camera's algebra applied to a
scalar; nothing new is needed to animate it.

A layer is also what an interactive action names (below), and what the budget
reads: a layer that stays invisible over the horizon is not loaded, and one
about to appear is loaded ahead. Neither is written in the document.

Open: the order of imagery layers drawn together, and whether the
environment's parts (sea, atmosphere) are layers or stay apart.

### Overlay elements

Exists: `tuile-overlay`'s `OverlayMesh`: triangles relative to an f64 origin,
premultiplied colours, optional normals, and how the mesh meets the scene
(`OverlayDepth`, `OverlayBlend`, `OverlayEyes`, `OverlayShadow`). That is a
renderer's input, not an author's.

An overlay layer holds **elements**. An element is a shape, an anchor and a
style, and the engine tessellates it into `OverlayMesh`es.

```yaml
overlay:
  - { ribbon:   { along: flight, until: clock, width_m: 12 }, colour: by-climb-rate }
  - { marker:   { at: { series: flight } }, label: "{speed} km/h" }
  - { marker:   { at: summit }, label: "3 842 m", depth: always }
  - { cylinder: { at: turnpoint-2, radius_m: 400, height_m: 500 }, shadow: project }
  - { polygon:  { ring: landing-field }, drape: ground }
  - { mesh:     { source: wind-sock } }
```

| | |
|---|---|
| shapes | `line`, `ribbon`, `polygon`, `marker`, `label`, `cylinder`, and `mesh` for geometry brought whole |
| anchors | a place; a series at the clock (the element moves); the screen (a fixed fraction of the frame) |
| style | colour, width, size, opacity: each a constant or a **signal** |
| meeting the scene | the four `OverlayMesh` settings, per element, with the layer's as default |
| on the ground | `drape` lifts a shape onto the relief; the engine does it, where today it is the host's |

What two existing hosts do with `OverlayMesh` today bounds this part. A film
host implements `tuile_film::Overlays` and makes every mesh again each frame
for that frame's camera; a handheld host does the same in its own engine, and
draws its labels and badges in the platform's interface over the map, at
positions the engine projects. Both draw a trail, a badge and markers, each in
its own code. Five things follow.

- **Most elements depend on the camera.** A trail of constant width on
  screen, a badge turned to the eye, an instrument set in the camera's space:
  they are tessellated every frame, not when they change. An element's sizes
  are therefore in metres **or in lines of the picture**, and it states what
  it faces: the world, the camera, the screen.
- **Text has two renderers.** Glyph outlines triangulated into the scene (a
  film), or the platform's own text over the picture (a handheld). A label
  says which it accepts; a host without the first draws the second at the
  position the engine gives.
- **Values are bound, not written.** A label reads a channel of a series at
  the clock (`"{altitude} m"`), with a format; the document holds no number
  that changes.
- **Light.** An overlay's colours are the picture's own light and the scene
  does not dim them; a film host dims them itself at dusk and at night. An
  element states whether it follows the scene's light.
- **What no shape covers** (a figure on a string, a studio's end card) is an
  element the host registered under a name, as a custom source is.

Elements are added in three ways, through the same model: written by the
author; added by a host at run time (`scene.layer("flight").add(element)`);
shown or hidden by an interactive action.

New work: the tessellation of each shape, draping against the ground
contract, labels, and elements registering what they hold in the budget.

### Environment

Exists: the scene clock (`time`, `timeOffset`, `timeRate`), the atmosphere,
the sea, lighting, stars.

```yaml
environment:
  clock: { at: "2026-06-21T19:42:00Z", rate: 30 }
  atmosphere: light
  sea: on
```

### Camera and time

Part 1. In the document a camera is a pose signal, and the pace is a clock.

```yaml
camera:
  then:
    - follow: { subject: { smooth: [ { series: flight }, 1.5 ] },
                heading: { pursue: [ { bearing: [ { series: flight }, { centre: flight } ] }, 60, 30 ] },
                pitch: 45, distance: 3500 }
    - blend: { over: 3 }
    - follow: { subject: { series: flight }, heading: { keys: [[0, 0], [20, 540]] },
                pitch: 25, distance: 400 }
  clear: { clearance_m: 60 }
pace: { keys: [[0, 0], [30, 1200], [50, 1400], [90, 5400]] }
```

### Interactive passages

Exists: `CameraController::drive` and `release`; nothing that says *when* a
person may take the camera, or what a tap does.

A scene is a film by default. A **passage** is a span of it where the person
has a hand:

```yaml
chapters: { launch: 0, climb: 30, summit: 75 }

passages:
  - during: [30, 50]
    camera: { orbit: { about: { series: flight }, pitch: [10, 80], distance: [200, 3000] } }
    clock: runs
    resume: { blend: 2 }
  - at: summit
    camera: free
    within: { radius_m: 5000, above_m: [50, 4000] }
    clock: holds
    ends: { tap: continue, after: 20 }
    resume: { blend: 3 }

targets:
  - { on: task/turnpoint-2, tap: { go: climb } }
  - { on: hud/layers,       tap: { toggle: city } }
```

- **`camera`**: what the hand may do: nothing, look around from the planned
  eye, orbit a subject within limits, or move freely within a region. Each is
  a mode of `CameraController` with bounds.
- **`clock`**: runs, holds, or follows the hand (a scrub).
- **`ends`**: a tap on a target, a delay, or the end of the span.
- **`resume`**: the planned camera takes over with a `blend` from wherever it
  was left.
- **`targets`** name an element or a layer and an **action** from a closed
  set: `go` to a chapter, `show`, `hide` or `toggle` a layer, `hold`,
  `continue`. No expression, no script.

One law holds the whole part together: **a scene with every passage ignored
is still a whole film.** The planned camera is defined across each passage,
and that is what a film render, a terminal or a host without input plays.
Interactivity is added to a film, never needed by it.

### What stays out of the document

- Credentials and tokens.
- Code, in any form.
- The graphics budget, whole: cache sizes, loads in flight, memory, and the
  kind of session too. None of it is written; all of it is derived (below).
- Diagnostics and display switches.
- The host's own interface.

## The budget is derived from the document

The document never addresses the graphics budget. The budget reads the
compiled scene, and gets from it what it guesses today.

| the budget needs | derived from |
|---|---|
| the kind of session | a camera that is whole and never yields is a known path; sampled by a film it is a film; where a person may take the camera, a known path whose confidence falls as that moment nears, then an interactive session |
| the views to come | `at(now + τ)` on the compiled pose signal: exact poses, where the motion model has only a forecast |
| when each is due | the pace: the clock gives scene time, the player gives the lead |
| what may be asked for at all | the sources, layers and tilesets the document names, and no others |
| what else holds GPU memory | overlays, the sea, the sky's tables: each registers as the scene compiles |
| the envelope | the device, live, as today |

Two consequences. A played scene needs no pose forecast while the signal
holds the camera: the forecast is for the hand. And the same document gives a
phone and a film a different budget without a word of it changing.

## How a document is played

```text
document ─▶ validate ─▶ resolve ─▶ compile ─▶ play
            schema      sources     signals    a host's loop
            bounds      credentials overlays
            capability  series
```

- **Validate.** Schema, bounds, and capability: the document lists what it
  needs, the host lists what it has, and a host that lacks something refuses
  with a sentence instead of drawing something else.
- **Resolve.** Names become sources, series and grounds through the host.
- **Compile.** Signals are sampled and solved, overlays are tessellated, the
  measures are computed.
- **Play.** An interactive host reads `at(now)` each frame and may hand the
  camera to a person. A film samples `at(k / fps)` and bakes. A stage export
  writes the same camera as animated transforms.

| host | plays | note |
|---|---|---|
| desktop and handheld viewer | everything | through `ViewerHost` plus a scene |
| browser | everything the wasm build has | the compile step runs in the worker |
| game engine host | ground, tilesets, camera | the host's own renderer draws overlays or not |
| film | everything, sampled | a known future: the budget's film specification |
| terminal | ground and camera | |
| stage export | camera, globe prim | overlays as prims later |

## Authoring

The model is Rust with serde. The document is its JSON. A Python package is a
thin binding that builds the same expressions with operators, compiles them,
and returns the measures and a still:

```python
subject = series("flight").smooth(1.5)
heading = bearing(subject, centre("flight")).pursue(60, 30)
high    = follow(subject, heading, pitch=45, distance=3500)
camera  = high.clear(60).retime(pace)
report  = Scene(sources=..., camera=camera).compile()
```

No grammar of our own: a text language would need a parser, its messages, its
documentation and its versions, and would be less well written by people and
by models than typed Python.

## Order of work

1. The camera, steps 1 to 4: it stands alone and unblocks every author.
2. The scene model for sources, ground, imagery and environment: mostly a
   typed form of what the configuration file and the steering vocabulary say.
3. The controller plays a signal, and the viewer plays a scene (steps 5, 6).
4. The Python binding and a still from a scene.
5. Overlays.
6. Tilesets, after a fresh compatibility audit.
7. The film plays a scene.

## Open decisions

- Where the scene model lives: a new crate above `tuile-planetary` and
  `tuile-camera`, depended on by every host, or inside `tuile-core`.
- Whether `Pose` carries roll.
- Whether a document may reference another (a shared look, a shared pace).
- Whether an action may ask the host for something of its own (open a page,
  start a recording), through a name the host registered.
- The versioning rule: what a host does with a newer document.

## What this proposal rests on, and what it has not read

Read: the public items and module documentation of `tuile-camera`; the
steering vocabulary, the configuration file's header and the host contract of
`tuile-viewer`; `tuile_planetary::Sources`; the workspace's crate list.

Not read: the bodies of the `path` functions; `tuile-film`'s look and
overlays; `tuile-overlay`'s types; `tuile-tape`'s session format; the 3D
Tiles decoder as it stands today; `tuile-bevy`; `tuile-usd`. Each part above
needs that reading before it becomes a plan.
