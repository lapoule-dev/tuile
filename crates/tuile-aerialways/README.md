<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# tuile-aerialways

Aerial lifts in the scene: cable cars, gondolas, chairlifts, drag lifts.
Pylons stand on the ground, stations sit at the ends of each line, and the
ropes hang between them in catenaries.

The lifts come from outside the engine, as a GeoJSON document; the engine
never fetches map data of its own. What this crate makes is
`tuile_overlay::OverlayMesh` — the shapes every renderer of overlays draws —
so the interactive viewer, a film and a host's own renderer draw the same
lifts from the same document.

## The document

A GeoJSON (RFC 7946) `FeatureCollection` — or a single `Feature` — in
WGS 84 longitude and latitude, degrees. Members this crate does not read
are ignored (an `attribution`, a feature's `id`, other properties).

**A lift** is a `LineString` (or a `MultiLineString`, a lift a part) whose
properties say which kind it is:

| property | | |
|---|---|---|
| `aerialway` | required | `cable_car`, `gondola`, `mixed_lift`, `chair_lift`, `drag_lift`, `t-bar`, `j-bar`, `platter`, `rope_tow`, `zip_line` or `goods`. Any other value (`station`, `magic_carpet`, …) leaves the feature out |
| `name` | optional | text |
| `height` | optional | the height of its pylons' tops over the ground, metres: a number, or text that starts with one (`"25"`, `"25 m"`). Anything else, or a value not in (0, 300], is ignored |

The line goes from one station to the other: its **first and last
positions are the stations**, and the positions between are its pylons.

**A pylon** may also be stated by a `Point` feature with
`"aerialway": "pylon"`, at the same position as a vertex of the line (to
about a centimetre — the same node, in a document built from a map
database), and an optional `height` as above, which wins over the line's.
When a line has at least one vertex with a pylon Point on it, **only** such
vertices are pylons, and its other interior vertices only bend the drawing;
otherwise every interior vertex is a pylon.

**The ground** under a support is a third coordinate when the document
gives one — metres above the **WGS 84 ellipsoid**, not above sea level —
on the line's position or on the pylon's Point. Without it, the host's
ground answers (`Aerialways::place`), and a line waits until it answers for
every one of its supports.

```json
{
  "type": "FeatureCollection",
  "features": [
    { "type": "Feature",
      "properties": { "aerialway": "cable_car", "name": "Upper section" },
      "geometry": { "type": "LineString",
                    "coordinates": [[6.8874, 45.8946], [6.8711, 45.8996, 3820.0]] } },
    { "type": "Feature",
      "properties": { "aerialway": "chair_lift", "height": "14 m" },
      "geometry": { "type": "LineString",
                    "coordinates": [[6.90, 45.93], [6.901, 45.931], [6.902, 45.932]] } },
    { "type": "Feature",
      "properties": { "aerialway": "pylon", "height": 18 },
      "geometry": { "type": "Point", "coordinates": [6.901, 45.931] } }
  ]
}
```

A malformed document is refused, naming the node
(`features[3].geometry.coordinates[1][0]: not a number`); a feature that is
well formed and not a lift is left out and counted (`Aerialways::skipped`).

## What is drawn

Each kind has defaults (`Kind::build`): its pylons' height and width, its
two strands' spacing (a loop's two sides, a cable car's two tracks), the
ropes of a strand (one; three for a cable car — two track ropes and a haul
rope), a rope's diameter, its stations' size, and its **sag**: a span hangs,
at its middle, a share of its horizontal length under the straight line
between its supports (4 % for a cable car, 2–3 % for the others). The curve
is the catenary through both supports (`Catenary`), so a steep span hangs
as a real rope does.

A rope is a ribbon turned to the eye, as wide as the rope or as
`Style::min_px` pixels at its distance, whichever is wider: one pixel and a
bit across however far away it is. Pylons are tapered boxes with a
cross-arm, stations plain boxes, both lit by their faces and widened the
same way. With `Style::shadows`, pylons and stations project their shadows
and a flat, invisible twin of each rope projects the rope's: see `mesh`.

## Use

```rust
use tuile_aerialways::{Aerialways, Meshes, Style, View};

let doc = Aerialways::from_geojson(r#"{
  "type": "Feature",
  "properties": { "aerialway": "gondola" },
  "geometry": { "type": "LineString",
                "coordinates": [[6.0, 45.0, 1000.0], [6.0, 45.004, 1300.0]] }
}"#).unwrap();
// Once, and again when the ground under the lifts has changed: the ground's
// height above the ellipsoid at a longitude and latitude in radians.
let placed = doc.place(&mut |_lon, _lat| None);
// Every frame the eye has moved enough to matter.
let mut meshes = Meshes::default();
let eye = placed.ecef(placed.lines[0].supports[0].top) + glam::DVec3::X * 500.0;
placed.draw(&View::of(eye, 0.8, 1080.0), &Style::default(), &mut meshes);
assert!(meshes.iter().count() > 0);
```

## Where it sits

Depends on `tuile-core` (geodesy) and `tuile-overlay`. No GPU, no I/O;
wasm-clean. Used by `tuile-viewer` (the `--aerialways` flag, the page's
`aerialways` option) and `tuile-film-native` (`tuile-film-render
--aerialways`).

A film host with overlays of its own wraps `tuile_film::aerialways::Lifts`
in its `Overlays`: it asks for the drawn ground each frame
(`Overlays::wants_ground`), stands the lifts on it and draws them for the
frame's camera. `tuile-film-gpu/tests/aerialways.rs` films a gondola and its
shadows on a GPU; `examples/wgpu-viewer/examples/aerialways_shot` takes the
viewer's own picture of a document, with and without its lifts.
