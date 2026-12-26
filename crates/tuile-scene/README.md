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
accepts it, digests it and compiles it into values an engine reads. It is
not wired to any renderer yet.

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
camera:                               # the host's own view when left out
  pose:
    eye: { lon: 0.1418, lat: 42.9365, height_m: 3100 }   # WGS 84 degrees, metres above the ellipsoid
    heading_deg: 290                  # clockwise from true north
    pitch_deg: 8                      # below the horizon: 0 level, 90 straight down
ground:                               # the host's own relief when left out
  from: { url: "https://tiles.example/terrain/layer.json" }   # or { catalogue: <id> }
  credential: TERRAIN_KEY             # a name the host resolves, never a value
  attribution: "Example relief"
layers:                               # the host's own pictures when there is no imagery layer
  - name: aerial
    kind: imagery
    from:
      tiles:                          # or { catalogue: <id> }
        template: "https://tiles.example/{z}/{x}/{y}.webp"
        scheme: webmercator           # or geographic; webmercator by default
        levels: [0, 19]
    attribution: "© Example"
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
  contrast: 1.05
  saturation: 0.95
  white_balance: daylight             # or three linear gains
  ground: lit                         # or flat
authoring:                            # the authoring tool's own value: any JSON
  example.editor: { control: [[6.208, 45.837], [6.265, 45.845]], routed: foot }
```

Every number of the sky, the atmosphere and the look is an **expression**:
a constant, or `{ keys: [[time, value], …] }`. Times strictly increase; the
value moves linearly between keys (an angle the short way round) and holds
before the first and after the last. Keys of the sky and the atmosphere are
read in scene seconds after `time.at`; keys of the look in shown seconds
after the first picture. Every other operator of the design is known by name
and refused as not in this version; the algebra lands in [`expr::Expr`],
which is `non_exhaustive` for that.

A **module** is declared, never run: `{ module: { from: { url }, digest:
"sha256:…", implements: <interface>, params: { name: type } }, with: { name:
value } }`. The model checks the digest's form, that the interface is the one
the place takes (`body`, `backdrop`, `medium`, `air`), and that every
argument names a declared parameter of its type.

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

**Not mapped yet** (the next lot): the sky. The engine computes the Sun and
the Moon from the date inside its renderers and has no input for a Sun set
by hand, the Moon or stars switched off, a body of the author's or a
backdrop; `ResolvedSky` carries them for when it does. Nor `look.ground:
flat`, which belongs to the renderers' lighting, not to the atmosphere crate.

## Not in this version

`chapters`, and a `pace` that varies; `needs`, `define` and `import`; a
camera other than one fixed pose (`follow`, `look_at`, keys of poses, spans,
hands), a pose's roll and field of view, a height above the ground; layer
kinds other than `imagery` and `tileset`, a layer's opacity and
`accept`, an imagery layer's visibility; the providers `archive`, `inline`, `tile-service`,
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
