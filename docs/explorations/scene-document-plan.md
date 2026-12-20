<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# The scene document: an order of work

A proposal. Nothing here is implemented, and the order is not decided. It
turns `scene-document-and-camera-algebra.md` into lots, each a pull request on
this stack, and adds what that document leaves out: the TypeScript package,
a tool server for a model, and the first stable version of the interface.

## What the work is for

Making a scene must be easy: an interactive one for a phone or a browser, or
a film. An author writes it in Python or TypeScript, or asks a model that
calls a tool server. All three produce the same document; every host plays
it. The measure of each lot is what an author can do after it that they could
not do before.

## Three rules that fix the order

- **One model, in Rust, with serde.** The document is its JSON. Python,
  TypeScript and the tool server are thin: they build the model's expressions
  and call its `validate` and `compile`. None of them holds a second copy of
  a rule.
- **The schema is emitted, never written.** The JSON Schema of the document
  comes from the Rust types. The TypeScript types and the tool server's
  inputs are generated from it, so a binding cannot drift.
- **Web equals desktop.** A lot that makes the viewer play something is done
  when the browser plays it too; the handheld apps follow through the same
  host contract.

## The lots

Each lot states what an author gains. A lot starts when the ones it names are
merged.

| lot | what | needs | an author can then |
|---|---|---|---|
| S0 | The open decisions settled: where the model lives, whether a pose carries roll, the versioning rule, references between documents, host actions | — | — |
| S1 | `Angle` and one `Pose` in the camera crate | S0 | — |
| S2 | Signals over scalars, angles and points; the operators that lift the existing path functions | S1 | — |
| S3 | Pose signals: follow, look at, clear, then, blend, retime | S2 | describe a camera in Rust |
| S4 | The expression as data: serde, a digest, refusals that name the node and the bound; the emitted schema | S3 | write a camera as JSON and be told what is wrong with it |
| S5 | The scene model: sources, ground, imagery, environment, camera and time; validate, capability, resolve | S4 | write a whole scene without overlays |
| S6 | The controller plays a signal and yields to a hand; the viewer plays a scene, desktop and browser; its three planners become signals, recorded goldens unmoved | S5 | open a scene in the viewer and in a page |
| S7 | Measures: rates and jerk of a compiled camera against a stated bound; a still of a scene at a time | S6 | judge a camera before a frame is drawn, and see one picture |
| S8 | The Python package: operators, `compile`, the report, the still | S7 | write a scene in a notebook |
| S9 | The TypeScript package: generated types, a builder, `play` in the page's worker | S6 | write and embed a scene in a web page |
| S10 | Passages and targets: when a hand may take the camera, what a tap does, the clock that runs, holds or follows | S6 | make a scene interactive |
| S11 | The handheld apps play a scene, passages included | S10 | ship an interactive scene to a phone |
| S12 | The tool server: validate, compile, measures and still as tools, the schema as their inputs | S7 | have a model write a scene and correct it from the refusals and the picture |
| S13 | Overlays: tracks, markers, labels, the head-up elements | S5 | draw over the ground |
| S14 | The film plays a scene, sampled; the budget's film specification derived from it | S6, S13 | render the same scene as a film |
| S15 | Tilesets, after a fresh compatibility audit | S5 | place 3D Tiles content in a scene |
| S16 | Version 1: the document's version 1 frozen with a conformance suite every host and binding passes; the model crate and both packages at 1.0 | all above | rely on a document being played the same next year |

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
  at all. The law that a scene with every passage ignored is still a whole
  film keeps S14 open.
- **The tool server (S12) after the still.** A model corrects a scene from
  two things: a refusal that names the node, and a picture. Before both
  exist the server would only pass JSON along.
- **Version 1 last (S16).** Freezing before the film and the handheld apps
  have played the document would freeze guesses. Until then the document
  carries version 0 and a host refuses what it does not know.

## What can run side by side

Three tracks after S6: authoring (S7, S8, S12), the page (S9), and the hand
(S10, S11). Overlays (S13) depend only on S5 and can start with S6.

## What this plan does not cover

- The bodies of the path functions, the overlay crate's types, the tape's
  session format and the film's look have not been read for this plan; S2,
  S13 and S14 each begin by that reading.
- How the Python package is built and published, and where the tool server
  runs, are decisions of S8 and S12.
- Nothing here says how long a lot takes.
