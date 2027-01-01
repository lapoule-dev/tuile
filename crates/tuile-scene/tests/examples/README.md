<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# Example documents

Provenance and licence of every file here: written for this repository,
under the project's licence (MIT OR Apache-2.0, copyright lapoule.dev).

- `design-*.yaml`: the examples of `docs/explorations/scene-language-design.md`,
  copied verbatim from the design (sections 5b and 7), comments included.
  They are fragments of a document: the tests put `scene: 0` before each.
  The one under a list item of the design (`design-5b-sky-bodies.yaml`) is
  taken out of the list's indentation, nothing else.
- `evening.yaml` and `evening.json`: one scene written in both notations,
  with different key orders and spellings of the same numbers. They must
  have one digest.
- `brought.yaml`: an author's medium, body and backdrop, declared as modules,
  and a constant body.
- `diagram.yaml`: no air, a Sun set by hand that turns, flat ground.
- `view.yaml` and `view.json`: a whole first scene — date, pace, a fixed
  pose, a relief by address and an imagery template — in both notations,
  one digest.
- `tilesets.yaml`: an imagery layer and three tilesets, from an address,
  a catalogue id and an asset service named by the host's name for it.
- `catalogue.yaml`: the ground and two imagery layers named by a source
  catalogue's ids, one with the name of a credential.
- `walk.yaml`: the first scene the documentation site shows. It names no
  source, and a test of `tuile-viewer` holds that every player takes it.
