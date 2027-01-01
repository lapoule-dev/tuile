<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# tuile-scene

The model of the scene document: its data, its refusals and its two
notations, for the parts that say **when it is and how fast it runs, what
shines, what the air does, how the picture is recorded, where the eye is,
and where the ground, its pictures and its 3D Tiles come from** — `time`,
`sky`, `atmosphere`, `look`, `camera`, `ground`, and the `imagery` and
`tileset` layers. The language and its reasons are in
`docs/explorations/scene-language-design.md`; this crate is the first of
its code.

Pure data. No renderer, no runtime, no I/O: it reads text, refuses or
accepts it, digests it and compiles it into values an engine reads. The
viewers and the film producer open a scene through it; each plays part of
the language (`docs/25-scene-support.md`).

```rust
let yaml = "\
scene: 0
time:
  at: \"2026-06-21T13:05:00Z\"
sky:
  sun: real
  stars: on
atmosphere:
  use: clear
  clarity: { keys: [[0, 0.2], [3600, 0.9]] }   # haze lifting through an hour
look:
  exposure_ev: auto
  contrast: 1.05
";
let document = tuile_scene::from_yaml(yaml)?;

// One scene, one digest, whichever notation it is written in.
let json = document.to_canonical_json();
assert_eq!(tuile_scene::from_json(&json)?.digest(), document.digest());

// Every default filled, then read as the engine's own types for an instant.
let scene = document.compile();
let air = tuile_scene::engine::air_at(&scene, 1800.0, 0.0);
assert!(air.params.is_some());
assert!(air.not_taken.is_empty());
# Ok::<(), tuile_scene::SceneError>(())
```

## The document

```yaml
scene: 0                              # the language's version; required
time:
  at: "2026-06-21T13:05:00Z"          # or `now`, the default
  pace: 30                            # scene seconds a shown second; 1 by default
                                      # or the clock: { keys: [[shown_s, scene_s or a date], …] }
  settle_s: 4                         # the film comes to rest over its last 4 shown seconds:
                                      # every clock slows to a stop, the film 2 s longer
camera:                               # the host's own view when left out
  pose:                               # or follow, below
    eye: { lon: 0.1418, lat: 42.9365, height_m: 3100 }   # WGS 84 degrees, metres above the ellipsoid
                                      # or { keys: … } of places, or { timed: … }
    heading_deg: 290                  # clockwise from true north; or { turn: … }
    pitch_deg: 8                      # below the horizon: 0 level, 90 straight down
  # follow:
  #   subject: <a place, keys of places, or { timed: { of: { line: … }, stops: [[along, when], …] } }>
  #                                   # or { timed: { of: …, along: { keys: [[shown_s, share, ease], …] } } }
  #   heading_deg: 70                 # the direction looked along
  #   pitch_deg: 26                   # looked down at the subject
  #   distance_m: 1030
  #   look_at: { offset: { of: subject, up_m: 210 } }   # or a place over time
  #   smooth_s: 3                     # the subject averaged over 3 s first: a calmer camera
  field_deg: 50                       # vertical field of view; the host's when left out
ground:                               # the host's own relief when left out
  from: { url: "https://tiles.example/terrain/layer.json" }   # or { catalogue: <id> }
  credential: TERRAIN_KEY             # a name the host resolves, never a value
  attribution: "Example relief"
  surveyed:                           # reliefs surveyed from the air, laid over
    - from: { catalogue: lidar.hd }   # `from`, in order. Empty: none is laid.
layers:                               # the host's own pictures when there is no imagery layer
  - name: aerial
    kind: imagery
    from:
      tiles:                          # or { catalogue: <id> }
        template: "https://tiles.example/{z}/{x}/{y}.webp"
        scheme: webmercator           # or geographic; webmercator by default
        levels: [0, 19]
    attribution: "© Example"
    pictures: photograph              # or reflectance: the ground's own colour, no light in it
  - name: snow                        # a layer above the first, laid over what is under it
    kind: imagery
    from: { catalogue: example.snow }
    opacity: 0.7                      # 0 to 1, or { keys: … } on the shown clock; 1 by default
    visible: { from: 12, for_s: 20, fade_s: 3 }   # in and out over 3 s; a cut by default
  - name: city                        # OGC 3D Tiles over the globe
    kind: tileset
    from: { url: "https://tiles.example/city/tileset.json" }   # or catalogue, or asset-service
    detail: 1.5                       # the host's screen-space error over 1.5; 1 by default
    visible: true                     # true by default
    ground: replaced                  # its content is the surface there, the default;
                                      # or kept: it stands on the ground (trees, buildings)
sky:
  sun: real                           # or off, or { azimuth_deg: 250, elevation_deg: 8 }
  moon: real                          # or off
  stars: on                           # or off
  bodies: [ … ]                       # the author's: constant, or a module
  backdrop: { module: … }             # the author's, in place of the stars
atmosphere:                           # or `off`
  use: clear                          # a shipped preset: clear, hazy
  clarity: 0.8                        # 1 after rain, 0 a hazy afternoon
  haze: { density: 0.3, top_m: 1800 }
  refraction: on
  aerial_perspective: on
  towns: { glow: 1.0 }
  medium: { module: … }               # the author's composition
  air: { module: … }                  # the author's whole air
look:
  exposure_ev: auto                   # or stops, or { keys: … }
  compensation_ev: 0.3                # over what the camera meters, or { keys: … }
  contrast: 1.05
  saturation: 0.95
  white_balance: daylight             # or three linear gains
  photo_shade: { own_facing: 0.5 }    # photographs shaded, not lit again; {} for the values given
  ground: lit                         # or flat
picture:                              # what is to be MADE of the scene, not what the scene is
  width_px: 1280                      # every value optional; a host's own stands under each
  height_px: 720
  fps: 24                             # pictures a second: the shown clock
  samples: 2                          # samples a pixel, on a side
  error_px: 3                         # the selection's largest screen-space error, in pixels
  encode: { codec: h264, mbps: 12 }   # for a host that records; one that shows and keeps none refuses it
authoring:                            # the authoring tool's own value: any JSON
  example.editor: { control: [[6.208, 45.837], [6.265, 45.845]], routed: foot }
```

Every number of the sky, the atmosphere, the look and the camera is an
**expression**: a constant, or `{ keys: [[time, value], …] }`. Times strictly
increase; the value holds before the first key and after the last. A key may
say how it leaves for the next one, `[time, value, ease]`: `linear` (the
default, and version 0's only meaning), `smooth` (from rest to rest),
`pass` (through the key without stopping: a monotone cubic, Fritsch and
Carlson 1980, whose slopes carry the speed across the key and never leave
the interval between neighbours) or `step` (held, then cut). An angle, and a
place's longitude, move the short way round. Keys of the sky and the
atmosphere are read in scene seconds after `time.at`; keys of the look and
the camera in shown seconds after the first picture. Every other operator of
the design is known by name and refused as not in this version; the algebra
lands in [`expr::Expr`], which is `non_exhaustive` for that.

**The parts read by several others** are named once, in `define` — a line, a
line `timed` by stops, a place, with a `name` or none — and read with `{ ref:
name }`. A document keeps its references as written; the compiled scene holds
what they name.

**The camera** is a span, or several one after another in `then`. A span is a
`pose` (an eye, a heading, a pitch, each an expression), or a `follow` (a
subject, a heading and pitch at which it is looked at, a distance; the eye
stands back along them). A span of `then` ends at its `until`: a chapter of
`time.chapters`, or a shown second. The last one's is the film's length.
`blend_s` is the shown seconds a span takes over from the one before, from the
instant it starts, a cut when left out; a span's own `blend_s` is its own
handover, 0 a cut, under any camera-wide one. A span may end where the one
before it ends: it lasts no time, is never on the picture, and the next one
takes over from the last one that is; `clear: { clearance_m,
level, smooth_s }` raises the eye to its clearance over the ground, never
lowers it, and smooths the raise when `smooth_s` says over what time.
A follow's `smooth_s` averages the subject's places over a window of so many
authored seconds centred on each instant, under a raised cosine, before the
eye stands back from them: a straight path at an even speed is kept as it is,
a corner is cut. Only the camera's subject is smoothed; a trail of the same
line is drawn as it is.
Four operators are read only where they mean something:

- `turn`, in a heading: `{ turn: { from_deg, start_s, rate_deg_s } }`, or
  `turns` with `over_s`. The heading follows `from_deg` (any angle
  expression) until `start_s`, then turns from wherever it is, unwrapped:
  one turn and a half is 540°. In a span of `then`, `start_s` left out is the
  span's start, and `from_deg` left out the heading the span before ends
  with, read once when the scene is compiled.
- `course`, in a heading: `{ course: { of: <timed line>, over_m } }`, the way
  the line is travelled, read over `over_m` metres of it.
- `timed`, in a place: `{ timed: { of: { line: [[lon, lat, height_m], …] },
  stops: [[along, when], …] } }`. `along` is a share of the line (0 to 1) or
  `{ along_m }`; `when` is scene seconds after `time.at` or a date. The
  place moves at a constant speed between stops, on the scene's clock; a
  repeated place is a dwell. In place of `stops`, `along` writes the progress on
  the shown clock, a share of the line from 0 to 1 — a constant, or `{ keys:
  [[shown_s, share, ease], …] }` whose eases carry the subject from key to
  key, a repeated share holding it while the world's clock goes on — and
  `along_m` the same in metres. It never goes back.
- `offset`, in a follow's `look_at`: `{ offset: { of: subject | <place>,
  up_m, east_m, north_m } }`, or `ahead_m` and `right_m` along the heading.
  The gaze only turns the line of sight; the eye stays where the follow put
  it.

[`ResolvedScene::view_at`](compile::ResolvedScene) evaluates the camera at a
shown second into a [`View`]: the eye, the heading, the pitch, the field.
With `clear`, the host first reads the ground
along the eye's path from its terrain source, at the level the document
states ([`ResolvedScene::ground_wanted`](compile::ResolvedScene),
`over_ground`), and until it has, `view_at` is an error that names
`/camera/clear`: every view after that is the raised one, a continuous function
of the shown second between two cuts, whatever relief a renderer has loaded.
[`View::camera`] is the camera that view is, and
[`ResolvedScene::marks`](compile::ResolvedScene) the shapes the route and the
names are on its picture, the same for a window, a page and a film; the host
gives the font.

**Imagery layers stack**, bottom first. The first one drawn is the ground,
drawn whole throughout: it takes neither an `opacity` nor a window, so the
globe never shows through it. Each layer above is laid over those under it at
its `opacity`, times how far its `visible: { from, for_s, fade_s }` window
has come in: rising over `fade_s` from `from`, falling over the last `fade_s`
of the window, a cut when `fade_s` is left out
([`ResolvedScene::imagery_opacity`](compile::ResolvedScene)). Both are read
on the shown clock, as the look's and the camera's keys are.

**The route and the names** are layers. A `trail` draws a timed line of
`define` up to the scene's clock, `width_ln` wide. A `text` writes, at a place
of `define`, words or `{ get: name }`, `size_ln` tall, both in lines, thousandths
of the picture's height: a phone, a desktop and a 4K film show the same drawing.
A name is drawn over the relief, a mountain before its place included, so
that it can always be read. Neither a `text` layer
nor a place's `name` is ever required, and none is made up: a place with no
name is a place like any other, and a layer that reads the name it has not
writes nothing. `visible` left out draws the layer throughout; `{ from:
<chapter or shown second>, for_s }` draws it for a time of the film, and for a
`text`, `{ near: { ref }, within_m, for_s }` each time a timed line comes
within a distance of its place, on the map.

A `text` is words, a field of its place (`{ get: name }`, or `{ get:
altitude_m }`: its height above the sea, the EGM96 geoid, to the metre, as
`3100 m`), or a list of both written one after the other: `[{ get: name }, "
", { get: altitude_m }]`, which writes nothing when its place has no name.
`under` is a second line under the first, written the same way, three
quarters of its size. `stalk: { length_ln, width_ln }` raises the words that
many lines over their place on a line standing on it, `width_ln` wide (2 when
left out), in the text's colour.

A **module** is declared, never run: `{ module: { from: { url }, digest:
"sha256:…", implements: <interface>, params: { name: type } }, with: { name:
value } }`. The model checks the digest's form, that the interface is the one
the place takes (`body`, `backdrop`, `medium`, `air`), and that every
argument names a declared parameter of its type.

**A camera may be an author's module** (`pose-signal`, the `signal`
module): `define: { rig: { module: { …, implements: pose-signal, params: {
passages: data, back_m: number } } } }`, and `camera: { use: rig, with: { … },
inputs: { subject: { ref: walk } }, until: 24 }`. A `data` parameter takes any
tree without null, passed whole. The laws of such a camera are the author's;
this crate names none. The host registers the module's implementation under
its digest (`Signals`, then `ResolvedScene::with_signals`): it is given the
arguments, the inputs as written, and the film's pictures once, then asked for
the pose at any shown second, which is the view to the bit. `time.pace: { use:
rig }` makes the module's instants the scene's clock. A module camera states
no `pose`, `follow`, `then`, `blend_s`, `clear` or `field_deg`, and no
`time.settle_s`: the module gives all of them.

**Sources** are written where they are used (section 6). A provider is
one of `url` (the ground: a quantized-mesh terrain's `layer.json`; a
tileset: its `tileset.json`), `tiles` (an imagery layer: a URL template),
`catalogue` (any place: the id of an entry of the source catalogue the host
loaded) or `asset-service` (any place: `{ service, asset }`, the service by
the host's name for it). The host resolves `catalogue` and `asset-service`,
from a catalogue it reads itself or from a server serving the same
catalogue; the document never says which. A
document never holds a credential: an address with user information or a
query parameter named as one of [`source::CREDENTIAL_PARAMETERS`] is
refused, and the source names its credential with `credential:` instead.

An imagery layer's `pictures` say what they are: a `photograph`, the
default, which carries the light of the day it was taken, or a
`reflectance`, the ground's own colour, lit by the scene alone.

**`authoring`** belongs to the tool the scene was written with: any JSON
value, whose shape the language does not say — the points a person placed
before a line was routed, how each stretch was made. It is carried through
reading and writing unchanged and read by nothing: no player, not
[`compile()`], and not the digest, so two documents that differ only there
are one scene. Every number in it is a double, as everywhere else. The
surfaces type it as their "any": `unknown` in TypeScript, `object` in
Python.

**Units and frames.** Places are WGS 84: longitude and latitude in degrees,
heights in metres above the ellipsoid, every number `f64`. Instants are
RFC 3339 with their zone, compiled to Unix seconds (UTC). Headings run
clockwise from true north; the pitch is the angle of the line of sight below
the horizon.

## Content the language has and this version does not draw

A scene that asks for something the design has is told so, with the kind
named, rather than being told it misspelled a word. Two matter now:

```yaml
layers:
  - { name: statue, kind: model,  from: { url: "https://a.example/statue.glb" } }
  - { name: square, kind: splats, from: { url: "https://a.example/square.spz" } }
```

- **`model`** — one asset placed in the world, rather than content inside
  a tileset's tiles. glTF 2.1 is what makes it worth having: a model may
  name **external files**, so one address brings a whole scene of them,
  and a node of it may be hidden or shown. It needs `from`, where it
  stands, how it is turned, and what of it is drawn. It waits on an engine
  that draws an asset outside a tileset's traversal, and on the glTF 2.1
  reader.
- **`splats`** — a cloud of Gaussian splats: not a mesh and not a point
  cloud, each splat an oriented ellipsoid whose colour changes with the
  direction it is seen from. It needs `from`, where it stands, and the two
  things that decide what it costs — how many degrees of its spherical
  harmonics are drawn, and how much of the cloud is drawn at all. It waits
  on everything: nothing here reads or draws a splat yet.

Both are drawn in the world, so both take the same `visible` as any layer:
`always`, from an instant, or from when a timed line comes near. Neither
is a reason for a surface of its own beside `layers`.

## A survey is laid over the ground, never the ground

A **surveyed relief** — a region's heights at a metre or less a sample — is
named under `ground.surveyed`, a list, and is laid over `ground.from` in
the order given: the finer ground where each reaches, the ground's where
it stops.

It is never the ground itself. A survey has no tile at all below the level
it begins at — level 12 for most, a few hundred metres a tile — so a globe
whose relief were a survey would have nothing coarse to draw anywhere
outside its box and nothing coarse inside it either: black, everywhere.
Named as `ground.from`, it is refused, and the refusal says where to name
it.

**Nothing is laid unasked**: a scene that says nothing lays none. Each
survey is read a box at a time from a service of its own, and the ones
that cover a place answer many times over for a view that spans it — over
one mountain valley, two of them answered 972 times with a refusal. A
scene asks for the surveys it wants, or goes without.

A survey that cannot be read is left out with a warning and the ground
under it is drawn: a service that is down costs detail, never the ground.

## Curves built from curves

Every expression is a literal or an object of **one key, the operator**.
This version reads four where a number, an angle or a triple is:

```yaml
contrast: { keys: [[0, 1.0], [30, 1.1]] }                  # a function of time
heading_deg: { add: [90, { keys: [[0, -5], [10, 5]] }] }   # a base and a motion
pitch_deg: { mul: { of: { keys: [[0, 1], [10, 2]] }, by: 3 } }  # a value times a number
field_deg: { lerp: { from: 50, to: 42, by: 0.5 } }         # a share of the way
```

- **`add`** sums two arguments or more, number by number. An angle sums as
  it is written — the short way round is for *moving between* two angles,
  not for adding them.
- **`mul`** multiplies a value by a **number**, whatever the value is: an
  angle times an angle has no meaning, an angle times a number has.
- **`lerp`** takes a share of the way from one value to another, "between"
  being the value's own: an angle the short way, a triple channel by
  channel. The share is held to nought and one rather than clamped in
  silence.

Each stands where the language bounds a value, because the model can say
what range it takes over the whole clock: a constant is a point, keys lie
between their keys, a sum's range is its arguments' summed, a product's is
the least and greatest of the four corner products (a negative factor
included), and a share of the way never leaves its two ends. It is wider
than the curve in places — a sum of two keys never both at their greatest
at once never reaches the sum of the two — and that is the safe side.

Where a **place** is read the algebra is not read: summing two places or
scaling one has no meaning on an ellipsoid, and a share of the way between
two is what `keys` already gives. The refusal names where it *is* read.

## Two notations, one tree

JSON is read whole; YAML through the strict profile of the design
([`read`]): the core schema of YAML 1.2 (`on`, `off`, `yes`, `no` are
strings), no anchors, aliases, merge keys or tags, one document, no
infinity or NaN. A duplicate key is refused in both. Both readers give the
same tree, which one reader turns into the model, so the two notations
cannot drift apart. That reader is serde's: the model's types derive
`Deserialize`, so the keys a part reads, those it requires and the words it
takes are the types' own, and a deserializer that walks the tree
(`decode::Node`) gives each refusal its type and the path of its node.
Ranges and conflicting keys are checked once the document is read.

The **canonical form** is RFC 8785 (JSON Canonicalization Scheme) of the
model, and the **digest** SHA-256 of it without the authoring value, written `sha256:<64 hex>` — the form
the language already uses to name an import or a module. Comments, key order,
notation and the spelling of a number leave it unchanged. JSON numbers are
read correctly rounded (serde_json's `float_roundtrip`), like Rust's own
parser on the YAML side, so a number has one double in both notations.

The **JSON Schema** (draft-07) is emitted from the types
([`schema::json_schema`]) and committed as `schema/scene.schema.json`; a
test holds the two equal. The schema gives the shape; the ranges, the order
of key times and the conflicts between keys are the model's refusals. It is
for editors and schema tools.

The **language surfaces' types** are derived from the same Rust types, not
from the schema: with the `types` feature (off by default, never in the wasm
build), every type of the document also derives `specta::Type`, and
`types::typescript` writes the TypeScript declarations from what it
collects. Generic types are written once per value, named by it
(`ExprNumber`, `ExprAngle`, `KeysNumber`…); optional keys are
omittable and never `null`. `tests/types.rs` holds the committed files equal
(`TUILE_SCENE_WRITE_TYPES=1 cargo test -p tuile-scene --features types --test
types` rewrites them).

## Refusals

Every refusal is a [`SceneError`]: a [`Path`] (a JSON Pointer such as
`/sky/bodies/0/with/period`) and a typed [`ErrorKind`]. A
key, operator or form that the design has and this version does not read is
refused as [`ErrorKind::NotInThisVersion`] or
[`ErrorKind::OperatorNotInThisVersion`], never as a typo and never misread.
The first refusal is reported, not all of them.

A player may refuse more than the language does. Which construct each player
draws, refuses or silently ignores is in
[`docs/25-scene-support.md`](../../docs/25-scene-support.md), written by a
test.

Ranges come from the engine: the numbers it tunes are refused outside the
ranges of `tuile_atmosphere::tuning` (`KNOBS`), read from it, not copied.
Numbers it does not tune are refused only where they stop being physical (a
length at most zero, a negative radiance).

## Defaults and the engine

[`compile()`] fills every default. Each is the engine's current value: the
medium's from `tuile_atmosphere::params`, the white balance from
`SkyLook::default`, the presets' turbidities and the look's contrast and
saturation written once here with a test that holds them equal to the
engine's. Where the engine has no value, the compiled scene keeps `None`
and says so. Overrides apply in the calibration's order: defaults, preset,
then `clarity` (which maps 1 to the clear preset's turbidity and 0 to the
hazy one's, linearly).

`atmosphere.physical`, the calibrated defaults' own numbers (the medium's
profiles and coefficients, the planet's), is refused as not in this
version. It comes back with the atmosphere crate's own types for those
numbers, so that the defaults file and the scene read one definition.

[`engine::air_at`] reads a compiled scene at an instant as the engine's own
types — `AtmosphereParams` for the medium, `LookTuning` and a white balance
for the look — and lists in `not_taken` every node the engine on this commit
cannot take: a haze, the towns' glow, refraction on, aerial
perspective off, a brought medium or air, flat ground.

[`host::sky`] says what a host draws of `sky`: the Moon and the stars from
the date, and the Sun from the date or **where the scene sets it**
(`sky.sun: { azimuth_deg, elevation_deg }`), handed back as a
[`host::PlacedSun`] for the host to place. One direction for the whole of
what is drawn: a Sun whose angles change with time is refused at the angle
that changes. A host that lights only from the date refuses a stated Sun
itself ([`host::Sky::no_placed_sun`]) rather than dropping it — the film
places one, the interactive viewer does not yet.

**Not mapped yet** (the next lot): the rest of the sky. The engine computes
the Moon from the date inside its renderers and has no input for the Sun or
the Moon switched off, the stars switched off, a body of the author's or a
backdrop; `ResolvedSky` carries them for when it does. Nor `look.ground:
flat`, which belongs to the renderers' lighting, not to the atmosphere crate.

## Not in this version

A chapter at a date of the scene; `needs` and `import`; a definition other
than a line, a timed line or a place; a span left to a hand, a blend, a field
or a clearance of one span, a clearance over a path with no end; a camera-wide
`look_at` and a pose's `looks_at`, a pose's roll, a height above the ground; a
timed line's `law`, `start`,
`arrive`, `between` and `scale`, its `heights` and points without a height;
a tileset shown for a time of the film; sizes in pixels
of the picture (`width_px`, `size_px`) or on the ground (`width_m`); layer
kinds other than `imagery`, `tileset`, `trail` and `text`, the opacity of a
layer other than an imagery one, a fade other than an imagery layer's,
`accept`, an imagery layer shown near a timed line; the providers `archive`, `inline`, `tile-service`,
`host` and `collection`, an imagery layer from a TileJSON
address and a relief from elevation tiles; every operator but `keys`; the domains of section 4 beyond
constant and time (the validator of domains has nothing to refuse until an
operator reads something else); the `[sun]`, `[moon]`, `[look]` and
`[camera]` keys of the calibrated defaults' schema that section 6.5 of the
calibration places in `sky` and `look`; running a module.

## Dependencies

- `tuile-atmosphere`, for the engine's defaults, ranges, RFC 3339 reader and
  parameter types. Wasm-clean; its GPU side is a feature not enabled here.
- `yaml-rust2` 0.13, without default features: the YAML 1.2 event parser the
  profile is built on. It is pre-1.0, which the wasm rule of the workspace
  asks to justify: it is the maintained continuation of the oldest pure-Rust
  YAML parser, passes the YAML test suite, has no unsafe parser and no
  dependency on a platform, and only its event interface is used, so a
  replacement touches one module (`read`).
- `specta` 2.0 (a release candidate) and `specta-serde`, behind the `types`
  feature only: the derive the surfaces' types are written from. Not in the
  wasm path, so the workspace's wasm rule does not bind it; pinned exactly,
  since its interface still moves between candidates. Its own TypeScript
  exporter is used for nothing: it writes floats and optional keys as
  nullable, which the language is not.
- `schemars` 1, for the emitted schema; `sha2`, for the digest;
  `serde_json` with `float_roundtrip`. That feature unifies across the
  workspace: every crate that reads JSON floats reads them correctly
  rounded, at some cost in parsing speed.
