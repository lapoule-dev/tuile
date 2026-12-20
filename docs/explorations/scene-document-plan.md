<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# The scene document: an order of work

A proposal. Nothing here is implemented, and the order is not decided. It
turns `scene-document-and-camera-algebra.md` and the language's design
(`scene-language-design.md`) into lots, each a pull request on
this stack, and adds what that document leaves out: the TypeScript package,
a tool server for a model, the first stable version of the interface, and
above all what each lot **removes**.

The scene document is not a layer added over today's interface. It replaces
it. Every way a host states a scene today — steering commands, the
configuration file, the options of the web package, sources by asset number,
the glide, the driven camera — ends as either the document or nothing.

## What the work is for

Making a scene must be easy: an interactive one for a phone or a browser, or
a film. An author writes it in Python or TypeScript, or asks a model that
calls a tool server. All three produce the same document; every host plays
it. The measure of each lot is what an author can do after it that they could
not do before.

## Five rules that fix the order

- **A lot lands with its removal.** The pull request that makes the document
  say something deletes the older way of saying it, in the same change, with
  the tests moved over. No period where both are accepted, no switch between
  them, no deprecated alias kept "for a release". What an older surface could
  express and the document cannot is listed in the lot and decided there:
  added to the document, or dropped on purpose.

- **One model, in Rust, with serde.** The document is its JSON. Python,
  TypeScript and the tool server are thin: they build the model's expressions
  and call its `validate` and `compile`. None of them holds a second copy of
  a rule.
- **A host has no way in but the language.** Two crates are the interface:
  the scene model and the player. Each lot makes private, in the crates
  below, what it replaces; a census of the public interface is one of the
  checks from S5 on, and must show no scene-stating item left below by S16
  (`scene-language-design.md`, section 12). An author's own code comes by tracing,
  sampling or a module, and meets the same interface.
- **The schema is emitted, never written.** The JSON Schema of the document
  comes from the Rust types. The TypeScript types and the tool server's
  inputs are generated from it, so a binding cannot drift.
- **Web equals desktop.** A lot that makes the viewer play something is done
  when the browser plays it too; the handheld apps follow through the same
  host contract.

## What the document replaces

What exists today, what takes its place, and the lot that removes it. The
public interface breaks at each of these lots; each is a minor release of the
0.x line with its entry in the changelog, until version 1 (S16).

| today | where | replaced by | removed in |
|---|---|---|---|
| `GlobeCamera` as the interchange pose, `predict::Pose` | camera crate | one `Pose`; `GlobeCamera` stays inside renderers only | S1 |
| path functions over slices as the public camera vocabulary | camera crate `path` | signals; `path` becomes the private numeric kernel | S3 |
| the configuration file (terrain asset, imagery layers, substitute layer) | viewer `config_file`, TOML | the scene's sources, ground and imagery | S5 |
| sources by asset number in the host contract | `ViewerHost`, planetary `Sources` | sources named by the document, resolved by the host; the host keeps credentials only | S5 |
| the glide between two views | viewer `app/flight` | `keys` on a great circle, a signal | S6 |
| the driven camera and the tape replay's driver | viewer `app/tape`, `control` | `play` of a signal; a tape is a `series` | S6 |
| steering commands that state the scene: goto, north, imagery layer, tileset on or off, scene clock | viewer `steer`, URLs | "open this document" and the layers' closed tap actions | S6, S10 |
| the web package's scene options: `sources`, `view`, `time`, `timeOffset`, `timeRate`, `lighting`, `tilesets`, `tilesetFilter` | `ViewerOptions` | one `scene` option | S9 |
| the handheld apps' launch arguments and plist keys that state a scene | viewer bundle | a document handed to the host | S11 |
| the overlay vocabulary of each host | overlay crate, film, head-up elements | the document's overlay elements | S13 |
| the film's camera, look and per-frame order as its own input | film crates, pack | a scene, sampled; the pack stays as the baked form | S14 |
| tilesets offered by asset and switched by a command | `TilesetOffer`, steer | the document's tilesets | S15 |

What a host keeps, because the document must never hold it: credentials and
tokens, the device and its backend, the graphics budget's envelope, the
host's own interface, diagnostics and display switches, telemetry. Steering
commands and options of that kind stay, and are the whole of what is left of
those surfaces.

## The lots

Each lot states what an author gains. A lot starts when the ones it names are
merged.

| lot | what | needs | an author can then |
|---|---|---|---|
| S0 | The open decisions settled: where the model lives, whether a pose carries roll, the versioning rule, references between documents, host actions | — | — |
| S0b | Standing participants in the budget: one contract (lifetime, bytes from dimensions, need, accept, floor), a registry instead of the class enum; the atmosphere's tables, the Moon, the stars and the night lights registered through it; a conformance test that charged bytes equal created bytes | — | nothing yet: every part of a later scene is in the budget by construction |
| S7c | `timed` (a line given times by a published law of progress), `light` as a value and a query, `aligns`, and sources with a date | S7 | a planned route plays in real light; a host asks when a place is in the sun without drawing |
| S8a | The signal graph: named values given by every part, `of` to read them, dependency order per frame, loops refused unless broken by `previous`, values of the drawn picture one frame late; brought code declares what it reads and gives | S7 | a camera follows the light, an atmosphere follows the camera, in a film and live alike |
| S1 | `Angle` and one `Pose` in the camera crate; every public signature that exchanged a `GlobeCamera` or a `predict::Pose` takes `Pose` | S0 | — |
| S2 | Signals over scalars, angles and points; the operators that lift the existing path functions | S1 | — |
| S3 | Pose signals: follow, look at, clear, then, blend, retime; `path` leaves the public interface | S2 | describe a camera in Rust |
| S4 | The expression as data: serde, a digest, refusals that name the node and the bound; the emitted schema | S3 | write a camera as JSON and be told what is wrong with it |
| S5 | The scene model: sources, ground, imagery, environment, camera and time; validate, capability, resolve. The configuration file and sources by asset number are removed; an importer turns an existing configuration file into a document once | S4 | write a whole scene without overlays |
| S6 | The controller plays a signal and yields to a hand; the viewer plays a scene, desktop and browser. The glide, the driven camera and the tape's driver are removed for signals, recorded goldens unmoved; the steering commands that state a scene are removed for "open this document" | S5 | open a scene in the viewer and in a page |
| S7 | Measures: rates and jerk of a compiled camera against a stated bound; a still of a scene at a time | S6 | judge a camera before a frame is drawn, and see one picture |
| S7b | The player's reports and queries: anchors, project, height, pick, verdicts, clock, credits | S6 | have a host draw its own interface exactly over the scene, and refuse a bad film |
| S8 | The Python package: operators, `compile`, the report, the still | S7 | write a scene in a notebook |
| S8b | Tracing: a function written over the language's values in Python, TypeScript or Rust becomes an expression; the algebra widened (trigonometry, `select`, `integrate`, `filter`, `solve`) until today's cameras are expressible; sampled results as data | S8, S9 | write their own camera in their own language and have it play everywhere |
| S8c | Modules: the extension interfaces, the sandboxed runtime in each host, fuel and determinism, digests | S8b | ship logic the algebra cannot say |
| S8d | Traced expressions compiled into the engine's shading: a layer's `surface`, the air's `medium`, a whole `sky`; the shipped atmosphere re-expressed as the default `medium` with unchanged pictures | S8b | bring their own layer look and their own atmosphere |
| S9 | The TypeScript package: generated types, a builder, `play` in the page's worker. `ViewerOptions` loses its scene options for one `scene`; the package's major version moves | S6 | write and embed a scene in a web page |
| S10 | The camera's spans left to a hand (`look`, `orbit`, `free`, `scrub`), each with its planned fallback; chapters; a layer's tap and its closed actions | S6 | make a scene interactive |
| S10b | Input sources (`gestures`, `attitude`, `position`), stateful camera operators and queries inside a camera, so an interactive controller is a camera like any other; camera actions a host or a tap asks for (`fly_to` by glide, arc or cut; `follow`, `frame`, `go`); the engine's generic controller shipped as a library camera; the controller's options (heading by north, course or compass, idle turn, attitude); `keep_visible` and `keep_in_zone`; the queries `visible`, `ready`, `hidden`, `height` along a line; `accept`; insets; lifecycle | S10, S7b | write their own interactive camera above the language, and build an application on it alone |
| S11 | The handheld apps play a scene, hand spans included; their scene-stating launch arguments and plist keys are removed | S10 | ship an interactive scene to a phone |
| S12 | The tool server: validate, compile, measures and still as tools, the schema as their inputs | S7 | have a model write a scene and correct it from the refusals and the picture |
| S13 | Layers, first kinds: `path`, `trail`, `scatter`, `icon`, `text`, `polygon`, `mesh`; data-driven properties (`get`, `scale`); draping and height above ground by the engine; each host's own overlay vocabulary is removed | S5 | draw data over the ground |
| S13b | Layers, the 3D kinds: `column`, `arc`, `grid`, and `model` (a glTF object placed, oriented and animated), each registered in the budget | S13 | raise data in 3D and place objects in a scene |
| S13e | Camera and screen space: layers attached to the eye or the picture, on the shown clock; units in lines; `picture`, `card`; a model's bindings; formats with a locale and a zone; shadows; inserts | S13 | make readouts, titles, captions and pictures part of the scene |
| S13c | Patches: a running scene changed by a path and a value, on every surface; picking reported to the host | S6, S13 | change a scene while it plays |
| S13d | The connector for a layer framework of the web: its layer list translated into a document's layers, and the browser-only path where the framework draws beside the engine | S9, S13b | bring an existing data visualisation onto the globe |
| S14 | The bake and the render take a compiled scene and a `play` block (size, rate, eyes, range): poses, layer names, the look and the overlay trait leave their interfaces; the chunk law tested; frozen film digests must not move, or the lot stops for a decision | S6, S13 | render the same scene as a film, in chunks on a farm |
| S15 | Tilesets, after a fresh compatibility audit; `TilesetOffer` and the tileset commands are removed | S5 | place 3D Tiles content in a scene |
| S16 | Version 1: the document's version 1 frozen with a conformance suite every host and binding passes; a census of the public interface showing no scene-stating surface left outside the document; the workspace, the model crate and both packages at 1.0 | all above | rely on a document being played the same next year |

## Why this order

- **The camera first (S1 to S4)**, as the proposal says: it stands alone, it
  is where authors lose the most time today, and the expression as data is
  what every binding is generated from.
- **Playing before binding (S6 before S8 and S9).** A binding whose result
  cannot be opened is a binding nobody can check. The still (S7) is the
  smallest thing that closes an author's loop, so it comes before Python.
- **TypeScript needs only the viewer playing a scene**, so S9 can run beside
  S7 and S8.
- **Interactivity (S10, S11) before overlays and the film.** A film can be
  made today by other means; an interactive scene on a phone cannot be made
  at all. The law that a scene whose every `hand` is ignored is still a whole
  film keeps S14 open.
- **The tool server (S12) after the still.** A model corrects a scene from
  two things: a refusal that names the node, and a picture. Before both
  exist the server would only pass JSON along.
- **Removal with each lot, not at the end.** A surface kept beside the
  document is a second truth that every later lot must keep in step. Removing
  it at once is also the proof: the viewer's own menus, tests and examples
  must then be written against the document, or they do not compile.
- **Downstream hosts break at S5, S6, S9, S11 and S14.** Each of those lots
  carries a migration note: the old call, the document that says the same,
  and what has no equivalent. A host pins the release before a lot until it
  has moved.
- **Version 1 last (S16).** Freezing before the film and the handheld apps
  have played the document would freeze guesses. Until then the document
  carries version 0 and a host refuses what it does not know.

## What can run side by side

Three tracks after S6: authoring (S7, S8, S12), the page (S9), and the hand
(S10, S11). Overlays (S13) depend only on S5 and can start with S6.

## What this plan does not cover

- The census behind the replacement table comes from the proposal's reading
  and from the web package's declared options. The steering vocabulary, the
  game-engine plugin, the stage export and the C interface of the stage
  plugin have not been read line by line: S0 begins with a full census of
  the public interface, each item marked "document", "host" or "removed".

- The bodies of the path functions, the overlay crate's types, the tape's
  session format and the film's look have not been read for this plan; S2,
  S13 and S14 each begin by that reading.
- How the Python package is built and published, and where the tool server
  runs, are decisions of S8 and S12.
- Nothing here says how long a lot takes.
