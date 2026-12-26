<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# The scene language: a design

A design, before any implementation. It takes the proposal of
`scene-document-and-camera-algebra.md` and settles the shape of the language
itself: how its parts are written, how they compose, and how four authoring
surfaces — Rust, Python, TypeScript and a tool server for a model — say the
same thing. `scene-document-plan.md` orders the work.

Nothing here is implemented. Each section ends with what is still open.

## 1. What the language is for

Someone who wants a scene — interactive on a phone or in a page, or a film —
describes it and does not program the engine. Everything they would otherwise
ask the engine for by a call is said in the language:

- where the ground and its pictures come from;
- what time it is, what shines, what the air does and how the picture is
  rendered;
- where the camera goes, and at what pace;
- what is drawn over the ground: tracks, markers, extruded shapes, 3D
  objects, and the layers of a data visualisation;
- when the camera is planned and when it is left to a person's hand, and
  what a tap does.

The language replaces the interface that says these things today. It does not
sit beside it.

## 2. Seven rules

1. **A document is data; code reaches it by three stated roads.** A
   document is a value, and playing one runs nothing that was not declared.
   That is not a ban on code: an author must be able to bring their own
   camera, their own layer, their own anything, written in Rust, Python or
   TypeScript. Section 5b says how — traced into the algebra, sampled into
   data, or carried as a sandboxed module named by its digest — and what
   each road costs.
2. **Intents, never volumes.** Nothing about memory, caches or loads in
   flight is written. The graphics budget reads the compiled scene.
3. **One vocabulary of expressions for everything that varies.** The camera's
   path, a layer's opacity, the sun's exposure, a column's height by a data
   attribute: all are expressions of the same algebra. Learning it once is
   learning the language.
4. **Everything has a name, and names compose.** A source, a series, a shot,
   a colour scale, a look: each is defined once under a name and referred to.
   A scene is assembled from named parts, and a part can come from another
   document.
5. **A known set, extended in the open.** The language knows a list of
   operators, layer kinds and actions, so every host can say whether it
   plays a document before playing it. An author extends that list with
   their own implementations (section 5b); an extension is declared, named
   by its digest, and sees the language's interface and nothing below it.
6. **The language is the whole interface.** A host states a scene through a
   document and changes it through patches, and has no other way. Section 12
   says what that takes away from a host, and how it is enforced.

7. **Every part can read every other.** A part gives named values, and any
   expression may read them: a camera that follows the light, an atmosphere
   that follows the camera. Couplings are not a list of special cases; they
   are the one graph of section 4b.

## 3. The shape of a document

```yaml
scene: 0                       # the language's version
needs: [tilesets, models]      # capabilities the document requires

define:     { … }              # named expressions, parts and sources (sections 5, 6)
time:       { … }              # the date, and how fast it runs (section 7)
sky:        { … }              # the sun, the Moon, the stars (section 7)
atmosphere: { … }              # the air: what it scatters, hides and tints (section 7)
look:       { … }              # how the camera renders the picture (section 7)
ground:     { … }              # the relief everything stands on (section 6)
layers:     [ … ]              # everything drawn, the sea included, in order (section 8)
camera:     { … }              # where the eye is: planned, or left to a hand (section 9)
```

Eight parts, each optional but `scene`. An empty document is a globe under
today's sky, seen from far, with the host's default sources.

### Two notations, one document

A document is a tree of maps, lists, strings, numbers and booleans. It has
two notations, and every host reads both.

- **JSON** is the interchange form: what a program emits, what a tool server
  returns, what is stored and shared.
- **YAML** is the hand's form: comments, little punctuation, readable
  expressions. It is what the examples of this text use.

They must mean the same thing, so the YAML accepted is a **strict profile**,
not the whole of it:

- the core schema of version 1.2 only: `no`, `on`, `yes` are strings, never
  booleans;
- no anchors, aliases or merge keys (naming and reuse are `define`'s work),
  no tags, one document per file;
- a duplicate key is refused, in both notations;
- a number is a number in both: `1.10` is 1.1, and a version or an
  identifier that looks like one must be quoted — the schema says which
  fields are strings, and a number found there is refused with that advice.

A document's **digest** is taken on its canonical JSON (sorted keys, shortest
numbers), never on the text: the same scene written in either notation, with
or without comments, has one digest, and a film names itself by it. The
profile's reader is one implementation, in Rust, compiled to every target;
no surface parses YAML with its own library.

Open: the cost of that reader in the wasm build, to be measured; if it is
not negligible the browser reads YAML in the page's worker only.

## 4. Expressions

### Values

| type | what | example |
|---|---|---|
| `number` | f64, with an optional unit suffix in its key (`_m`, `_deg`, `_s`, `_px`) | `width_m: 12` |
| `angle` | wrapped, interpolated the short way | `heading_deg: 350` |
| `point` | a place: longitude, latitude, height above the ellipsoid or the ground | `{ lon: 6.86, lat: 45.83, above_ground_m: 50 }` |
| `pose` | an eye and where it looks | section 9 |
| `colour` | a hex string is sRGB, as every design tool writes it; four numbers are linear RGB with alpha | `"#ffb000"` |
| `text` | a string with bound fields | `"{altitude} m"` |
| `bool` | | |

Geospatial values are f64 in the document and in the model, to the local
frame of each drawn chunk.

### The one encoding

A literal is itself. Everything else is an object with **one key, the
operator**, whose value is its arguments:

```yaml
opacity: 0.8                                   # a constant
opacity: { keys: [[40, 0], [42, 1]] }          # a function of time
opacity: { ref: fade-in }                      # a named expression
height_m: { scale: { of: { get: floors }, by: 3.2 } }   # a function of data
```

An expression has a **domain**: what it may depend on.

| domain | depends on | where it is allowed |
|---|---|---|
| constant | nothing | everywhere |
| scene time | the world's clock: a date that moves | the world: series, the sky, the atmosphere, layers in the world |
| shown time | the camera's clock: seconds of picture since the start | the camera, the look, and layers attached to the camera or the screen |
| feature | one row of a layer's data (`get`) | a layer's per-feature properties |
| feature × time | a row and the layer's clock | per-feature properties of an animated layer |
| view | the camera: its pose, the distance to a thing, the lines of the picture | sizes, visibility, and — for what faces or follows the eye — positions and orientations |

The validator computes an expression's domain and refuses one used where its
domain is not allowed, naming the node. That single check is what keeps the
language closed: a camera cannot depend on a feature, a source cannot depend
on time.

### Operators

Four families. The table gives the families, not the full list; the full
list is the emitted schema.

| family | operators | notes |
|---|---|---|
| time | `keys`, `series`, `smooth`, `envelope`, `leash`, `pursue`, `shift`, `velocity`, `retime`, `then`, `blend`, `clear` | the camera algebra of the proposal, unchanged |
| arithmetic | `add`, `mul`, `lerp`, `clamp`, `min`, `max`, `select` | on numbers, angles, points and colours where it has a meaning |
| data | `get`, `scale` (linear, log, quantile, threshold, ordinal), `format`, `match` | a feature's attribute to a number, a colour or a text |
| place | `place`, `bearing`, `centre`, `diagonal`, `offset`, `on_ground` | points from points |
| progress | `timed` | a line without times becomes a series, by a law of progress |
| light | `light` | at a place and an instant: where the sun and the Moon stand, and whether the relief hides them |

No loop, no recursion, no user function. What needs a loop is the author's
program, which emits the document.

### A line without times: `timed`

A planned route is a line; it has no clock, so `time.pace`, `follow` and a
trail revealed "up to now" have nothing to read. `timed` gives it one:

```yaml
define:
  walk: { timed: { of: { ref: route }, law: tobler, start: "2027-07-14T07:30:00+02:00" } }
```

The result is a `series` like any other. The law is the author's choice
among published ones, each with its own parameters and no default of the
engine's: `constant` (a speed), `naismith` (Naismith 1892: time from
distance and climb), `tobler` (Tobler 1993: speed from slope),
`munter` (the Munter method: effort units from distance and height), or a
`scalar-signal` of the author's (section 5b) that returns a speed from
slope, height and distance done. `scale` stretches the result; `arrive`
may replace `start`. Heights are read from the ground as drawn, inside the
budget, and the computed series is part of the compiled scene, so its
digest covers it.

### Light as data: `light`

The scene already knows where the sun and the Moon stand: it draws them.
`light` gives the same answer as a value, at a place and at an instant of
scene time, so a property, a camera or a query may read it:

| field | gives |
|---|---|
| `sun.elevation`, `sun.azimuth` (and `moon.…`) | the body's direction as the air shows it from that place: the same lifted direction the picture is lit by |
| `sun.hidden` (and `moon.hidden`) | whether the relief stands between the place and the body |
| `sun.lit` | the body is above the horizon and not hidden |
| `moon.phase` | the lit fraction |

```yaml
- kind: trail
  from: { ref: walk }
  colour: { match: { of: { light: { at: here, get: sun.lit } },
                     cases: { true: "#f2c14e", false: "#44546a" } } }
```

There are no named states of the day and no palette in the language: an
author derives "dusk" from an elevation and chooses the colours. The
positions come from the engine's ephemerides (the published algorithms of
Meeus), the occlusion from the ground as drawn. Evaluated per element it
is bounded: the validator refuses a `light` whose cost per frame it cannot
bound, and a per-element use on a static layer is computed once per
interval of scene time, not per frame.

Open: whether `select` (a conditional) is worth its cost in the validator, or
`match` over a closed list of cases is enough.

## 4b. Parts read each other: one graph of signals

A scene is not a set of parts that each follow the clock on their own. The
camera may depend on the light, the atmosphere on the camera, a layer on
both. The language says this once, for all of them.

**Every part gives named values**, read with `of`:

| part | gives, among others |
|---|---|
| `time` | `scene`, `shown`, `pace`, `chapter` |
| `camera` | `eye`, `looks_at`, `height_above_ground_m`, `speed_m_s`, `heading_deg`, `pitch_deg`, `field_deg`, `subject`, `distance_to: <place>` |
| `sky` | each body's direction, phase, and whether it is up |
| `atmosphere` | `visibility_m`, `clarity`, the transmittance between two places |
| `light` | section 4's value, at any place |
| `ground` | the height at a place, the slope, whether a place is hidden from another |
| a layer | its `opacity`, its `extent`, the properties it declares as `gives:` |
| a source | its series and features, its latest row and its age for a stream |
| the host's inputs | gestures, attitude, position, and what the host names |

```yaml
atmosphere:
  clarity: { lerp: [ 0.6, 0.95, { scale: { of: camera.height_above_ground_m, linear: [[0, 0], [4000, 1]] } } ] }
camera:
  follow:
    subject: { series: walk }
    heading: { add: [ { of: light.sun.azimuth, at: camera.subject }, 180 ] }   # the sun behind the eye
layers:
  - name: labels
    opacity: { scale: { of: { camera.distance_to: { ref: summit } }, linear: [[2000, 1], [9000, 0]] } }
```

**The validator builds the graph and orders it.** Each frame, the values
are evaluated once, in dependency order, before anything is drawn. What
follows:

- **A loop is refused**, with the cycle named — unless the author breaks it
  with `previous: <value>`, which reads the value of the frame before. This
  is the unit delay of every signal-flow and dataflow language, and it is
  the only state an expression may hold besides `smooth` and the filters of
  the algebra.
- **It is the same in a film and live.** The graph is a function of scene
  time, shown time, the data and the recorded inputs; it reads no clock of
  the machine. A recorded session replays to the same values.
- **Brought code is in the graph too.** A traced function, a module's
  `pose-signal` or `medium` (section 5b) declares the values it reads and
  the values it gives; it is ordered and checked for loops like the rest.
  A camera written in Python reacts to the atmosphere by reading
  `atmosphere.visibility_m`, nothing else.
- **What comes from the drawn picture is one frame late, by nature.** The
  mean luminance of the frame, what was picked under a point, whether a
  layer reached its level: these exist after the draw. They are given as
  `previous:` values only, so an exposure that follows the picture is
  written as what it is — a feedback with a delay — and an author damps it
  with `smooth`.
- **Cost is the validator's to bound.** A value read per element (a `light`
  per vertex of a trail) is refused when its cost per frame cannot be
  bounded; a value read once per frame is free of that check.
- **The budget reads the same graph.** A part whose need depends on another
  (detail that follows the camera's speed) states it as an expression; the
  budget sees the need, never the reason.

What this does not make: a general-purpose reactive program. There are no
events here, no branches that create parts, no unbounded state; taps and
patches (section 10) change a scene, the graph only carries values through
it.

## 5. Composition

Three mechanisms, in rising power, and nothing beyond them.

**Names.** `define` holds named expressions and parts; `{ ref: name }` uses
one. A reference is checked for type and for cycles when the document is
validated.

```yaml
define:
  subject:   { smooth: [ { series: flight }, 1.5 ] }
  fade-in:   { keys: [[40, 0], [42, 1]] }
  by-climb:  { scale: { of: { get: climb_ms }, domain: [-3, 0, 3],
                        range: ["#2060ff", "#ffffff", "#ff4020"] } }
```

**Parts with parameters.** A definition may take parameters and be used with
arguments. It is substitution, done once at validation; a part cannot refer
to itself.

```yaml
define:
  orbit:
    params: { about: point, radius_m: number, turns: number, over_s: number }
    is: { follow: { subject: { param: about },
                    heading: { keys: [[0, 0], [{ param: over_s }, { mul: [360, { param: turns }] }]] },
                    pitch_deg: 30, distance_m: { param: radius_m } } }

camera:
  then:
    - { use: orbit, with: { about: { ref: summit }, radius_m: 1200, turns: 1, over_s: 20 } }
    - { blend: { over_s: 3 } }
    - { use: orbit, with: { about: { ref: lake }, radius_m: 600, turns: 0.5, over_s: 12 } }
```

This is what makes a library of shots, looks and layer styles possible: a
library is a document with only `define`.

**Imports.** A document may import the `define` of another by address and
digest. The digest is mandatory: a scene's meaning must not change because a
library did.

```yaml
import:
  - { from: "https://scenes.example/shots.json", digest: "sha256:…", as: shots }
camera: { use: shots.orbit, with: { … } }
```

Open: whether imports are resolved by the host at load, or flattened by the
authoring tool so that a played document is always whole. Flattening keeps
hosts simpler and offline play trivial; it is this design's leaning.

## 5b. Bringing your own code

The cameras, layers and laws that ship are a library, not the limit. An
author must be able to supply their own implementation of anything — a
camera rig, an operator, a pace law, a constraint, a layer, a format, a
provider — in Rust, Python or TypeScript. Three roads, tried in this order.

### Road 1: traced — your function becomes an expression

The author writes ordinary code in their language, over the language's
value types. Those types are symbolic: an operation on them does not
compute, it records. Calling the function once yields the expression tree,
and the engine — in Rust, on every target — evaluates it.

```python
@camera
def chase(flight, t):
    subject = flight.at(t).smooth(1.5)
    speed   = flight.channel("speed").at(t)
    back    = lerp(400, 2500, (speed / 60).clamp(0, 1))      # farther when faster
    side    = 30 * sin(t / 7)                                # a slow weave
    return follow(subject, heading=flight.heading(t) + side, pitch_deg=35, distance_m=back)

scene = Scene(camera=chase(series("flight")), …)
```

```ts
const chase = camera((flight, t) => {
  const speed = flight.channel("speed").at(t);
  return follow(flight.at(t).smooth(1.5),
                { distance_m: lerp(400, 2500, speed.div(60).clamp(0, 1)), pitch_deg: 35 });
});
```

```rust
#[camera]
fn chase(flight: Series, t: Time) -> Pose {
    let back = lerp(400.0, 2500.0, (flight.channel("speed").at(t) / 60.0).clamp(0.0, 1.0));
    follow(flight.at(t).smooth(1.5)).pitch_deg(35.0).distance_m(back)
}
```

The three produce the same expression, with the same digest. Nothing of
Python or TypeScript is left in the document: the algebra is rewritten into
the engine's, transparently, and the result plays on a phone, in a page and
in a film, deterministically.

What tracing can carry: arithmetic, the operators, `select` on a condition,
a loop whose count is known when traced (it is unrolled), calls to other
traced functions, parameters. What it cannot: a branch on a value known
only at play time written as the host language's `if` (the tracer refuses
it and says to use `select`), unbounded iteration, state kept between
calls, I/O, a library's native numerics. The algebra therefore needs to be
rich enough that road 1 is the usual one: general arithmetic and
trigonometry on every value type, `select`, `integrate` and `differentiate`
over time, `filter` (the smoothers as one family), `solve` (a bounded
fixed point or minimisation over a scalar), and reductions over a series.

### Road 2: sampled — your program's result becomes data

Any code at all — a solver, a neural network, a physics library — may run
**when the scene is authored**, and hand over what it computed: a series of
poses, a table, a mesh. The document holds that data, by digest. It plays
everywhere and is as deterministic as a file.

```python
poses = my_optimiser(track, terrain)             # anything: numpy, a model, hours of compute
scene = Scene(camera=sampled(poses, per_second=60).clear(60), …)
```

Its limit is that it is fixed: it cannot answer a hand, a live source or a
change of pace. The engine's operators still apply on top of it (`clear`,
`blend`, `retime`), which recovers part of that.

### Road 3: a module — your code runs in the player

When the logic must run at play time and the algebra cannot say it, the
author ships a **module**: code compiled to a sandboxed, portable binary
(WebAssembly), implementing one of the language's extension interfaces.

```yaml
needs: [modules]
define:
  my-rig:
    module: { from: { url: "https://store.example/rig.wasm" }, digest: "sha256:…",
              implements: pose-signal, params: { stiffness: number } }
camera: { use: my-rig, with: { stiffness: 0.8 }, subject: { series: flight } }
```

- **Any language that compiles to it**: Rust directly; TypeScript and
  Python through their toolchains to that target, with the size and speed
  those bring. The authoring packages build and digest the module.
- **It sees the interface, never the engine.** A module is called with
  values of the language and returns values of the language. It has no
  file, no network, no clock of its own, no access to the GPU or the
  budget; what it needs of the world it asks through the same queries a
  host has (`height`, a series' row).
- **It is deterministic and metered**: fixed fuel per call, no threads, no
  randomness but a seeded stream the scene provides. A module that exceeds
  its fuel is a refusal, with a `planned` fallback where one is required.
- **A host says whether it runs modules.** It is a capability. A store that
  forbids downloaded code is met by bundling the module with the
  application, by its digest; a film render and a page run them freely.
- **A host that links Rust** may register a native implementation of the
  same interface under the same digest-named contract, for speed. It is the
  same interface: native code gets no more than a module does.
- **Beyond these interfaces, a host may register an extension**
  (`extensions.md`): statically linked code, named in a scene by an
  identifier and a major version, that contributes geometry the engine
  places and draws, or a **picture pass** — one WGSL function the engine
  calls for each pixel, in a slot of the frame it owns, and composes over
  the picture. That is more than a module gets, and only a host's linked
  code gets it: a module never contributes a picture pass. The extension
  records no GPU command, creates no GPU object and chooses no blend,
  target or order; the engine owns the pass, the bindings, the composition,
  the budget's bytes and the film's exactness.

### The extension interfaces

One per thing an author may replace. Each is small, and stated in the
language's own values.

| interface | given | returns | replaces or adds |
|---|---|---|---|
| `scalar-signal`, `pose-signal` | a time and the step since the last, parameters, its own state, the inputs it names, the queries | a value and its new state | an operator, a camera rig, an interactive controller, a pace law |
| `constraint` | a pose, the scene's queries | a corrected pose | `clear` and its kin |
| `layer` | the layer's data, parameters, and — if it asks — the view | geometry: positions, colours, the layer's settings | a layer kind |
| `surface` | at a point of a layer: its position, normal, the light reaching it, the layer's values | a colour | how a layer's surface looks |
| `medium` | a height, a wavelength band, parameters | what the air does there: scattering, absorption, the shape of the scattering | the atmosphere's composition |
| `air` | a direction, the bodies, the eye's height, parameters | radiance, and the transmittance along a ray | the atmosphere as a whole |
| `body` | a date, the observer's place | a direction, an apparent size, a radiance, a phase, and optionally a picture of its face | a sun, a moon, a planet: the shipped ephemerides or any other |
| `backdrop` | a direction, a date | the radiance arriving from beyond the air | the stars, a panorama, a nebula |
| `format` | a value, a locale | text | a number or date format |
| `provider` | a request for a tile, a feature set, rows | bytes or rows | a place content comes from |
| `scale` | a value | a number or a colour | a data mapping |

A `layer` module returns **geometry, not drawing**: the engine draws it,
with its depth, its light, its budget and its precision rules. That is what
keeps a custom layer correct on every host and inside the memory envelope,
and it is the line this design holds: an author may replace what is
computed, never how the engine draws or what it loads. The one widening is
a host's extension picture pass (above, and `extensions.md`): it composes
over the picture through a pass the engine owns, and still decides nothing
of how the engine draws the rest or what it loads.

### Your own layer

By any of the three roads, and the roads combine.

- **Traced**: a function from the layer's data (and the clock) to geometry
  in the language's shapes — points, paths, surfaces, instances of a model.
  `@layer def wind_barbs(stations, t): …` becomes an expression and plays
  everywhere. Most custom layers are this: an existing kind fed by an
  author's own arithmetic.
- **Sampled**: a mesh or a set of them, computed at authoring, by digest.
- **A module** implementing `layer`, when the geometry must be rebuilt at
  play time by logic the algebra cannot say.

How its surface **looks** is a separate, optional piece, the `surface`
interface: a traced function evaluated at each point drawn. Because it runs
for every pixel, it is traced only — the engine compiles the expression
into its own shading, for each graphics backend — never a module. The
engine still owns depth, the air between the eye and the layer, the
budget and the precision rules.

### Your own atmosphere

The atmosphere that ships is one model. An author may bring another, at one
of three depths.

1. **Its numbers** — `atmosphere.physical`: the profiles and coefficients of
   the shipped model, each an expression. A dusty planet, a denser haze
   layer, a different ozone column. No code.
2. **Its composition** — the `medium` interface: what the air scatters and
   absorbs at each height, as a traced function. The engine keeps its
   integration, its tables and its refraction, and computes them from the
   author's medium. This is how one writes Mars, a volcanic veil, or a
   medium fitted to measurements, and everything that depends on the air —
   the colour of the sun at the horizon, the aerial perspective on the
   ground, the twilight — follows consistently.
3. **The whole thing** — the `air` interface: the author's own model gives
   radiance and transmittance for a direction. Traced, the engine compiles
   it and evaluates it per pixel; as a module or sampled, it fills tables
   the engine reads (so it is refreshed as the sun moves, not per pixel).
   The engine then lights the ground and fades distant layers from the
   same answers, so the scene stays one picture.

```yaml
atmosphere:
  use: my-air                       # defined by tracing, sampling or a module
  with: { dust: 0.3 }
```

The fence is the same as for a layer: an author's atmosphere answers
questions the engine asks, in the language's values; it does not draw. And
`atmosphere: off` remains a model too — the one that answers nothing.

Open: what an `air` at depth 3 must also answer for the engine to light the
ground and place the refracted bodies consistently (irradiance at the
ground, the apparent elevation), and how much of the shipped model's
calibration tests a replacement must pass to be called conforming.

### Your own sky

`sky` is what lies beyond the air: the bodies that light the scene and the
backdrop behind them. Both can be the author's.

- **Bodies.** The shipped sky has the Sun, the Moon and the stars, placed
  by ephemerides at the scene's date. A `body` is anything that answers
  where it is, how large and how bright, at a date: a traced orbit, a
  sampled table of positions, a module. Two suns, another planet's moons,
  an eclipse rehearsed with a moved Moon, a studio light that never sets.

  ```yaml
  sky:
    bodies:
      - sun                                        # the shipped one
      - { use: my-moon, with: { period_days: 9.2 }, face: { ref: moon-map } }
      - { name: key-light, direction: { azimuth_deg: 220, elevation_deg: 35 },
          radiance: 4.0, colour: "#fff1dc", size_deg: 3 }     # a constant body
  ```

  Every body lights the ground and the air by the same path as the Sun
  does, is lifted by refraction, and is dimmed by the author's atmosphere
  if there is one. A body is a light; the engine does the lighting.
- **The backdrop.** What arrives from beyond the air where no body is: the
  shipped star catalogue, an author's own catalogue (a `table` source), a
  panorama (an `image` source in a stated projection), or a traced function
  of direction and date. It is seen through the atmosphere like everything
  else, so stars still redden and fade toward the horizon.

A scene can therefore replace the sky and keep the air, replace the air and
keep the sky, or replace both; each answers its own questions and the
engine composes them.

### Which road, when

| need | road |
|---|---|
| a camera or a law that is arithmetic over the scene's values | 1 |
| a result of heavy or exotic computation, fixed once computed | 2 |
| logic that must react at play time and that the algebra cannot say | 3 |
| anything evaluated for every pixel: a surface's look, an air, a backdrop | 1, or tables filled by 2 or 3 |

The authoring packages try road 1 first and say why when it fails, naming
the line. They never fall to road 3 silently: a module is a capability a
scene declares.

Open: the module format's exact profile and its cost in each host; whether
TypeScript and Python modules are practical in size, or whether road 3 is
in practice Rust plus the traced road for the others; the fuel a call may
spend; the list of algebra operators needed for road 1 to cover the
cameras that exist today.

## 6. Sources

A source is where content comes from. It is **not a part of the document**:
a part of its own would say twice what a layer already says. An `imagery`
layer that names a raster source which exists only for that layer is one
thing written in two places.

So a source is written **where it is used**, and named only when it is
shared.

```yaml
layers:
  - name: aerial
    kind: imagery
    from: { tiles: { template: "https://tiles.example/{z}/{x}/{y}.webp", levels: [0, 19] } }
    attribution: "© Example"
```

A source is named, in `define`, in the three cases where it is more than
one layer's business:

- **several things read it**: a flight's series feeds a trail, a 3D object
  and the camera;
- **nothing drawn reads it**: the relief feeds the ground, the camera's
  clearance and every draped layer, and is no layer itself;
- **a library provides it**: a set of sources shared by many scenes.

```yaml
define:
  relief: { source: { gives: terrain, from: { asset-service: { service: main, asset: 1 } } } }
  flight: { source: { gives: series, from: { url: "https://store.example/flight.mcap" },
                      time: t, channels: [lon, lat, altitude, speed, climb_ms] } }
ground: { ref: relief }
layers:
  - { name: track,  kind: trail, from: { ref: flight }, width_px: 3 }
  - { name: glider, kind: model, model: { url: "https://store.example/glider.glb" },
      from: { ref: flight }, at: clock }
camera: { follow: { subject: { series: flight }, pitch_deg: 45, distance_m: 3500 } }
```

`ground` is the one place outside `layers` that takes a source: the relief
is what everything stands on, and it is not ordered among drawn things.

A scene still says where each of its contents comes from, **one by one**:
one scene may take its relief from an asset service, its aerial pictures
from a third party's tiles, and its fine imagery from the host's own tile
service. Nothing about sources is global to a session.

The longer example below writes every source as a definition, to show the
forms side by side.

A source has two independent sides.

- **What it gives** (`gives`): the kind of content, which decides who may
  read it — a layer, the ground, an expression.
- **Where it comes from** (`from`): a provider, and that provider's own way
  of naming the thing.

```yaml
define:            # each entry below is `name: { source: { … } }`, shortened here
  relief:
    gives: terrain
    from: { asset-service: { service: main, asset: 1 } }
  aerial:
    gives: raster
    from: { tiles: { template: "https://tiles.example/{z}/{x}/{y}.webp",
                     scheme: webmercator, levels: [0, 19] } }
    attribution: "© Example"
  fine:
    gives: raster
    from: { tile-service: { service: own, layer: aerial-fine } }
    far:  { source: aerial, gap: 4 }          # a coarser source beyond a distance
  city:
    gives: tileset
    from: { url: "https://tiles.example/city/tileset.json" }
  flight:
    gives: series
    from: { url: "https://store.example/flight.mcap" }
    time: t
    channels: [lon, lat, altitude, speed, climb_ms]
  towns:
    gives: features
    from: { archive: { url: "https://store.example/towns.pmtiles" }, credential: store }
  glider:
    gives: model
    from: { url: "https://store.example/glider.glb" }
  summit:
    gives: point
    from: { inline: { lon: 6.865, lat: 45.833, above_ground_m: 0 } }
```

### What a source gives

| `gives` | content | read by |
|---|---|---|
| `terrain` | a relief | `ground` |
| `raster` | pictures by tile | an `imagery` layer |
| `tileset` | 3D Tiles content | a `tileset` layer |
| `features` | vector features with declared attributes | data layers, `get` |
| `series` | rows over time with named channels | `series`, `trail`, `get`, the camera |
| `model` | one 3D object | a `model` layer |
| `image`, `clip` | a picture, a short film | `picture`, `card` |
| `drawing` | a vector drawing | `icon`, `card` |
| `font` | glyph outlines | `text`, `card`, a model's text slots |
| `point`, `table` | a small value | expressions |

`features` and `series` declare their columns, so an expression over a
column that does not exist is refused before anything is fetched.

### Where it comes from: providers are modules

The language does not know every place tiles can come from, and must not.
A **provider** is a module: it adds one key to `from`, with its own
arguments and its own schema fragment, and it turns that into the engine's
source traits. The core ships a few; connectors bring the others.

| provider | ships with | names a thing by |
|---|---|---|
| `url` | the core | an address that speaks a protocol the engine knows (a tileset, a relief's layer description, a file) |
| `tiles` | the core | a URL template, a tiling scheme, a level range |
| `archive` | the core | a single-file tile archive, read by ranges |
| `inline` | the core | the value, written in the document |
| `asset-service` | a connector | a service the host configured, and an asset number |
| `tile-service` | a connector | a service the host configured, and a layer of its catalogue |
| `host` | the host | a name: bytes, features or rows the host provides; data, never drawing |

- **A connector names its service; the language does not.** `asset-service`
  and `tile-service` are roles. Which service stands behind `main` or `own`
  — its address, its account, its token — is the host's configuration, never
  the document's. The same scene plays against a test service and a
  production one without a word changing.
- **A scene declares the providers it needs** in `needs`
  (`needs: [provider/asset-service, provider/tile-service]`). A host that
  lacks one refuses the scene and names it, before anything is fetched.
- **A provider is data's door only.** It gives bytes, tiles, features or
  rows. It cannot draw, and it cannot see the camera except through the
  requests the engine makes of it.
- **What a provider may add to a source**: derived layers its service
  computes (a coarser level rebuilt on the server, a mosaic of several
  origins), stated as that provider's arguments. They are the service's
  contract, read by the provider, and stay out of the core's schema.
- **Credits follow the source.** Each source carries its attribution, or
  the provider fetches it; the scene's credits are gathered from the sources
  in use at each instant.

Modularity is one rule applied three times in this language: providers add
`from` kinds, connectors for layer frameworks add translations
(section 8), and libraries add definitions (section 5). None adds drawing
code, and each is declared in `needs`.

### Sources that grow

A `series` or `features` source may be a stream: rows arrive while the scene
plays (`from: { host: { name: live-tracks, stream: true } }`, or a provider's
own subscription). With `time.at: now` this is a live scene: a competition
as it happens, the watcher's own position. A patch is for changing the
scene; a stream is for data arriving. Device inputs the engine may read —
position, attitude — are named sources of this kind, offered by the host
and listed in `needs`.

A stream's rows arrive late and unevenly. A source may state a `delay_s`:
the scene shows the stream that much behind, and interpolates between the
rows it has — the entity interpolation of networked games — so a live
subject moves smoothly instead of jumping at each arrival.

### Sources with a date

Some rasters exist once per acquisition: a satellite pass, a season's
survey, a forecast step. Such a source states which one it wants:

```yaml
from: { collection: { url: "https://catalog.example/snow" }, at: scene, pick: nearest }
```

`at` is a date, or `scene` for the scene's own `time.at`; `pick` is
`nearest`, `latest_before` or `first_after`, with an optional `within`
beyond which the source is absent rather than wrong. The acquisition chosen
is reported with the source's `credits`, date included, so a picture always
says what day it shows. A collection is read through a provider (catalogues
of dated assets with a datetime query are a published convention); a scene
whose time moves across acquisitions swaps them as any layer swaps: the new
one active before the old is released.

### Credentials

Never in a document. A source may name a credential (`credential: store`);
the host resolves it with the rights of whoever is watching. An
`asset-service` or `tile-service` carries its own through the host's
configuration of that service.

Open: the columnar encoding accepted for `features` and `table`, and a size
above which a source must be tiled; whether a `far` substitute belongs to
the source (as here) or to the layer; how a provider's schema fragment is
versioned against the language's.

## 7. Time, sky, atmosphere and look

Four parts of the first level say when it is, what shines, what the air does
to that light, and how the camera records the result. They are separate
because an author changes them for different reasons, and because each has
its own truth: the first two are astronomy, the third is physics, the fourth
is photography.

### `time`: two clocks, and the layer that owns the second

A scene has two clocks, and confusing them is the commonest fault in a film
of a real event.

- **Scene time** is the world's: a date that moves. A moving subject on its
  track, the sun, the Moon, the haze and every number read from a series
  live on it.
- **Shown time** is the camera's: seconds of picture since the first one.
  The camera's own motion, a title that fades in, a readout's entry
  animation and a closing title live on it.

They are not two parts of the document. Scene time is `time`. Shown time
belongs to **the camera, and to the layers attached to it** (section 8): a
layer in the world reads the scene's clock, a layer in the camera's or the
screen's space reads the camera's. An author never chooses a clock; the
space of a thing chooses it.

`time` says how the first follows the second.

```yaml
time:
  at:    "2026-06-21T13:05:00Z"          # the scene's date at the first picture; or `now`
  pace:  { keys: [[0, 0], [30, 1200], [50, 1400], [90, 5400]] }
  chapters: { launch: 0, climb: 30, summit: 75 }      # shown seconds, or scene dates
```

- **`pace`** gives scene seconds elapsed for each shown second: a constant
  (`pace: 30`), a curve, or a law over data. Where the
  curve is flat, the world **holds** while pictures go on: the subject
  stands still as the camera turns, a picture stays up, a title plays. A hold is a flat pace, nothing more.
- **`at: now`** is a live scene: scene time is the wall clock, and sources
  may be streams (section 6).
- **The camera's expression does not change when the pace does.**
- A film's length is the shown time of its camera's last span.

### `sky`

```yaml
sky:
  sun:   real                        # or { azimuth_deg: 250, elevation_deg: 8 }
  moon:  real                        # or off; its phase follows the date
  stars: on
```

By default the sky is the real one for `time`. A document that sets the sun
by hand says so, and keeps a Moon only if it sets that too.

### `atmosphere`

The air is a part of its own. It is what turns a lit globe into a place: the
blue overhead, the red at the horizon, the distance fading, the valley's
haze, the towns' glow at night. It is physical, and it is the same air for
the ground, the layers drawn in it and the sky seen through it.

```yaml
atmosphere:
  use: looks.alpine-evening          # a named atmosphere, then overrides
  clarity: 0.8                       # 1: after rain; 0: a hazy summer afternoon
  haze:  { density: 0.3, top_m: 1800 }     # a layer of haze and where it ends
  refraction: on                     # the air lifts what is near the horizon
  aerial_perspective: on             # distance fades and tints the ground
  towns: { glow: 1.0 }               # the lights of towns at night
```

- **It can be absent.** `atmosphere: off` is a globe in space light: no sky
  colour, no fading. A host for a diagram wants this.
- **Its numbers are an author's, not the model's.** `clarity` and `haze` are
  what someone tunes; the scattering coefficients they stand for are the
  engine's, and a document that wants them exactly sets them under
  `physical:` and accepts that few hosts read all of them.
- **Each number is an expression of time.** Haze lifting through a morning
  is `{ keys: … }` on `haze.density`.
- **A layer says how it meets the air** (section 8): drawn in it, and faded
  by distance like the ground, or over it.
- **Room is kept for what is not built**: clouds, rain and fog are parts of
  the atmosphere when they exist; a document that names one today is refused
  by capability, not misread.

### `look`

```yaml
look:
  exposure_ev: auto                  # or a number, or { keys: … }
  contrast: 1.05
  saturation: 0.95
  white_balance: daylight
  ground: lit                        # lit by the sky, or flat as the pictures are
```

The look is the camera's, not the world's: two looks of the same scene show
the same air. A film and a phone may honour it differently, and say so by
capability.

### These three parts follow the engine's atmosphere, which is moving

`sky`, `atmosphere` and `look` describe a model that is being changed while
this design is written. The parts are settled only once these have landed,
and each is written to follow them, not to freeze today's knobs:

- **Bodies are seen and light the scene where the air shows them**
  (refraction by height). A body's `direction` or ephemeris in a document
  is always the true one; the lift is the atmosphere's, and
  `atmosphere.refraction` is the one place it is set.
- **The horizon and the limb** are being measured and corrected in the
  drawing. Nothing in a document may stand in for that correction: there is
  no "horizon softness" property.
- **The defaults come from a calibration**, a file of values fitted to
  public measurements and committed with the engine. `atmosphere.physical`
  reads the **same schema** as that file: a scene that writes nothing gets
  the calibrated defaults, a scene that writes a key overrides that key,
  and a preset (`atmosphere: { preset: … }`) is a named set of them. A
  document records the schema version it was written against.
- **Table sizes and other costs of the model** are the engine's, never a
  scene's.

### What none of the four holds

The number of march steps, table sizes, the camera's response curve: they
are quality, set by the host and its budget.

Open: which of the atmosphere's physical numbers are part of version 1;
whether `towns` belongs to the atmosphere or is a layer.

## 8. Layers

**Everything drawn is a layer, and a scene is their ordered list.** The
ground's pictures, a tileset, a track, a field of columns, a 3D object: one
notion, one way to show, hide, fade, order and pick.

### What every layer has

```yaml
- name: towns              # what actions and hosts refer to
  kind: column             # below
  from: { ref: towns }     # the layer's source: written here, or a named one
  visible: true            # bool expression of time
  opacity: 1               # number expression of time
  lit: false               # false, true, or { by: sky, floor: 0.35, tint: "#ffe9c8" }
  air: in                  # in the atmosphere (faded by distance), or over it
  space: world             # world, camera or screen (below)
  shadow: none             # none, casts, or projected on the ground
  depth: scene             # scene (hidden by relief), always, or ground (draped)
  blend: over              # over, add
  pick: true               # a tap on it is reported, with the feature
  zoom: [6, 14]            # view-domain visibility
  … the kind's own properties
```

### Space: the world, the camera, the screen

`space` says what a layer is attached to, and with it which clock it reads
and what it may depend on.

| `space` | attached to | positions in | clock | example |
|---|---|---|---|---|
| `world` | the ground | places | scene | a track, columns, a town's model |
| `camera` | the eye | metres in front of the eye, or lines of the picture at a depth | shown | a head-up readout, a reticle |
| `screen` | the picture | fractions and lines of the frame | shown | a title, a legend, a picture |

- **A camera layer is a head-up display.** It moves with the eye, is drawn
  for each eye of a stereo picture at its depth, and runs on the camera's
  clock. It may still *read* the world: a readout shows `{ get: speed }`
  of a series at the scene's instant, formatted for a language and a time
  zone (`format: { of: …, unit: km/h, locale: fr, zone: Europe/Paris }`).
  Its animation (an entry, a pulse) is in shown seconds.
- **Units in lines.** A size or an offset may be in metres (`_m`), pixels
  (`_px`) or **lines** (`_ln`: thousandths of the picture's height), which
  is what stays the same from a phone to a 4K film.
- **Facing.** A world layer's element says what it faces: the world, the
  eye (`face: eye`, a label turned to the viewer), or the eye
  about the vertical only. That is the view domain at work: the element's
  orientation is computed each frame from the camera.

### The kinds

| kind | draws | per-feature properties (expressions over `get`) |
|---|---|---|
| `imagery` | a raster source on the ground | — |
| `sea` | the water's surface where the ground is sea | — |
| `tileset` | a 3D Tiles source | — |
| `path` | lines along positions; a ribbon when it has a width in metres | colour, width; `extrude`: a vertical surface from the line down to the ground or to a height, as KML's extruded lines |
| `trail` | a series up to the clock: the track drawn as it is flown | colour, width |
| `scatter` | discs at positions | radius, fill, stroke |
| `icon` | pictures at positions, facing the eye | icon, size, angle |
| `text` | labels at positions | text, size, colour |
| `polygon` | filled areas, draped or extruded | fill, stroke, height |
| `column` | extruded prisms at positions | radius, height, fill |
| `arc` | curves between two positions | colours at both ends, width, height |
| `grid` | features gathered into cells, drawn as cells or columns | the aggregate to colour and to raise by |
| `model` | one 3D object at each position | orientation, scale, colour, animation clock; `bind`: a node's transform or a text slot set by an expression |
| `picture` | an image or a clip, in the world, before the camera or on the screen | — |
| `card` | a panel composed of pictures, drawings and bound text: a title, a legend, a caption | its fields |
| `mesh` | geometry brought whole | — |
| `beside` | a place in the order where a browser page's own layer framework draws | browser only; section 12 |

Three choices hold the catalogue together.

- **Positions are f64 and layers are drawn relative to the eye.** A layer's
  geometry is cut into chunks, each with an f64 origin and f32 offsets, as
  the overlay mesh is today. No layer is ever given raw f32 ECEF.
- **Sizes say their unit.** `width_m` is on the ground; `width_px` is on the
  picture and is tessellated for the camera. A property accepts one or the
  other, and the key says which.
- **Height says its reference.** A position is on the ellipsoid, above the
  ground, or draped on it. Draping and "above ground" are the engine's work,
  against the ground contract; today they are each host's.

A `model` is the 3D object of this language: a binary glTF, placed at one
position or at every feature, with an orientation (a heading, pitch and roll,
or "along the series"), a scale, and the clock that runs its animation. A
glider following its track is:

```yaml
- name: glider
  kind: model
  model: glider
  from: { ref: flight }
  at: clock                              # one instance, at the series' row for the clock
  orientation: { along: flight, bank: { get: bank_deg } }
  scale: 4
  lit: true
```

### Data-driven properties

A per-feature property is an expression in the feature domain. This is where
a data visualisation is written:

```yaml
- name: population
  kind: column
  from: { ref: towns }
  position: { place: [ { get: lon }, { get: lat } ] }
  radius_m: 800
  height_m: { scale: { of: { get: inhabitants }, kind: sqrt, domain: [0, 2e6], range: [0, 40000] } }
  fill:     { scale: { of: { get: growth }, kind: threshold,
                       domain: [-0.01, 0.01], range: ["#3060c0", "#e0e0e0", "#c04030"] } }
  opacity:  { ref: fade-in }
```

The engine evaluates these once per feature when the data or the expression
changes, into typed arrays; nothing is evaluated per frame unless the
expression is in the time or view domain.

### Working with a layer framework of the web

Many data visualisations of the web are already written as a list of layers:
a kind, a data set, and properties that are constants or accessors. This
language is deliberately close to that shape, so that one can be turned into
the other. There are three ways to work together, from the lightest.

1. **Translate.** A connector package (named for the framework it speaks,
   as connector crates are) turns such a layer list into a document's
   `layers`. A constant maps to a constant. An accessor written as a function
   cannot be data: the connector evaluates it over the rows and emits a
   column, or maps a recognised scale to `scale`. What has no kind here is
   reported, layer by layer, never dropped in silence.
2. **Draw in the engine.** The translated layers are drawn by this engine,
   with its depth against the relief, its light and its budget. This is the
   path that works on every host: a phone, a film, a headset.
3. **Draw beside the engine.** In a browser, the framework keeps drawing its
   own layers on the same page. The engine gives it, each frame, the view as
   that framework expects it (an eye in f64, a relative-to-eye view and
   projection, the viewport) and takes a `beside` layer in its order, so the
   framework's picture is composed at the right depth. Occlusion by the
   relief needs the engine's depth, which it exposes for that purpose. This
   path is a browser's only, and a document that needs it says so in `needs`.

The catalogue above is chosen so that the layer kinds most used in such
frameworks have a counterpart; the gap is listed and kept in the connector's
documentation. The engine itself, its crates and its documents name no
framework.

Open: the aggregation layers (`grid`) on the GPU or once on the CPU; the
`model` layer's cost in the budget; whether `host` layers may ask for the
depth buffer on handheld hosts.

## 8b. Every part of a scene is in the budget, by construction

Today a thing that holds GPU memory is in the graphics budget only if
someone wired it there by hand: tiles are, the atmosphere's tables, the
Moon's surface and the star table are not. A scene made of parts and layers
is the occasion to end that: **the budget's participants are the scene's
parts, and nothing draws that is not one.**

Each part and each layer kind implements one contract with the budget —
the descriptor of `budget-extensible-resource-classes.md`, which this design
adopts rather than restates — and the player registers it when the scene is
compiled. No host, and no author of a scene, registers anything.

| what a part declares | meaning | examples |
|---|---|---|
| its **lifetime** | `static` content that follows the camera; `versioned` content that follows a clock; `standing` content held while the part is active | tiles; a forecast's steps; the atmosphere's tables, a body's surface, the star table, an insert's picture |
| its **bytes**, from its own dimensions | computed from the same numbers that size its textures and buffers, never a literal; the peak of a rebuild included (the new allocation is active before the old is released) | a table widened in the engine is accounted without a line elsewhere |
| its **need** | what it asks for in this view, in the budget's one currency | a tileset's selection; a `standing` part: present or not, at a quality |
| what it **accepts** | the `accept` ladder of section 13: what may be given up, in order | `atmosphere: [full, reduced, off]` |
| its **floor** | what must never be withdrawn | the ground's coarse levels: black ground is a bug |

What follows from it:

- **No fixed reservation.** A standing part's bytes are in the shared pool
  and go back to it when the part is off or out of view. The split between
  parts follows the view.
- **The classes are the scene's, not an enum.** The budget's statistics,
  its audit and the viewer's budget view list the scene's parts and layers
  by name; a new layer kind appears there with no code elsewhere.
- **A part that an author brings** (section 5b) meets the same contract: a
  `layer` module declares its bytes and what it accepts, or the scene is
  refused. Sampled data is charged at its size.
- **Order of protection is the scene's order of meaning**, not of
  registration: the ground's floor, then what the camera's subject needs,
  then the rest by value.
- A conformance test holds it: the bytes the budget charges for a compiled
  scene equal the bytes of the resources actually created for it, for every
  kind.

The first parts to move are those that exist and are uncounted today: the
atmosphere's tables, the Moon, the stars, the night lights' own resources.
They land in the engine as standing participants before any scene document
exists; the document then only names what is already accounted.

## 9. The camera

There is one camera, over the whole scene. At some moments it is planned; at
others it is left to a person's hand. Both are the same thing — where the eye
is — and they are written in the same place, as the spans of one sequence.
There is no separate part for interaction.

```yaml
camera:
  then:
    - follow: { subject: { smooth: [ { series: flight }, 1.5 ] },
                pitch_deg: 45, distance_m: 3500 }
      until: climb                         # a chapter of `time`
    - hand: orbit                          # the person turns around the subject
      about: { series: flight }
      limits: { pitch_deg: [10, 80], distance_m: [200, 3000] }
      planned: { follow: { subject: { series: flight }, pitch_deg: 30, distance_m: 900 } }
      until: summit
    - hand: free                           # the person goes where they like
      within: { radius_m: 5000, above_ground_m: [50, 4000] }
      time: holds                          # the scene's clock waits
      planned: { use: orbit, with: { about: { ref: summit }, radius_m: 1200, turns: 1, over_s: 20 } }
      until: { tap: continue, after_s: 20 }
    - follow: { subject: { series: flight }, pitch_deg: 25, distance_m: 400 }
  clear: { clearance_m: 60 }               # holds for every span, a hand's included
  blend_s: 2                               # how one span hands over to the next
```

### Planned spans

A pose expression of time, as the proposal describes: `follow`, `look_at`,
`keys`, the operators, the laws. Two additions make it easy to compose.

- **A camera may look at a layer.** `{ subject: { centre: towns } }`,
  `{ frame: [flight, summit] }`: the eye and the distance that hold named
  things in the picture, with a margin in lines. An author who does not
  think in metres writes a shot this way.
- **Shots are parts.** `orbit`, `fly-along`, `reveal`, `top-down` ship as a
  library document (section 5), written in the language itself.

### Spans left to a hand

A span with `hand` says what the person may do, and within what.

| `hand` | the person may | bounded by |
|---|---|---|
| `look` | turn the eye from where the plan puts it | a cone |
| `orbit` | turn around and approach a subject | pitch and distance |
| `free` | move anywhere | a region and heights |

- **`planned` is mandatory.** Every span left to a hand also says what the
  camera does when no hand takes it. That is what a film render, a terminal
  and a host without input play, and what the picture shows until the first
  touch. It is the law of the proposal, made a rule of the grammar: **a
  scene whose every `hand` is ignored is a whole film.**
- **The hand-over is the camera's.** When a span ends, the next takes the
  eye from wherever it was left, over `blend_s`. Leaving a hand and joining
  two planned spans are one mechanism.
- **`clear` and the scene's bounds hold for a hand too.** A person cannot
  put the eye under the ground or outside `within`.
- **`time` in a span** says what the scene's clock does meanwhile: `runs`
  (the default), `holds`, or `by-hand`: the finger moves the scene's date
  back and forth along the span while the camera stays planned, to look
  again at a turn or a climb.
- **`in_film`** says what a render does with the span: `planned` (the
  default: it plays `planned`) or `skip`. A span that ends only on a tap is
  refused unless it also states a duration: a film must have a length.
- **A device may be the hand**: `hand: look` with `by: attitude` turns the
  eye as the phone is turned.
- **`until`** ends a span: a chapter, a duration, a tap, or the first of
  several.

### A hand is not a second thing: it is the camera reading an input

`hand` in a span is shorthand, and nothing more. There is one camera API.
A person's gestures and a device's attitude are **inputs** — streams, like
a series — and an interactive camera is a pose expression that reads them:

```yaml
camera:
  controller: globe            # a camera of the library that reads `gestures`
  with: { pitch_deg: [10, 85], distance_m: [50, 2.0e7] }
  planned: { … }               # what it does when the input is silent
```

`hand: look | orbit | free` are three such cameras, shipped in the library
with the engine's existing controller (drag, pinch, twist, inertia). They
are not a closed set and not a separate interface.

What the algebra needs for this, once, for every camera and not for hands
in particular:

- **Input sources**: `gestures` (events with phase and velocity),
  `attitude`, `position`, offered by the host and named in `needs`.
- **Operators with state**: a camera that integrates its input over time
  (`integrate`, `filter`, a spring, a decay) is already what `smooth` and
  `pursue` are. An author's own controller is a camera written with them —
  traced, or a module under `pose-signal` (section 5b) when it needs
  logic the algebra cannot say.
- **Queries inside a camera**: the ground under a point of the picture,
  so a drag can hold the place under the finger.
- **Insets**: the part of the picture the host's interface covers, given by
  the host, honoured by framing and anchors.

**An application's feel is that application's camera, not the engine's.**
The engine ships a generic controller. Whatever laws a product gives its
own camera are written in that product, over the same inputs, and shipped
with it; none is named or described in this language.

### What the shipped controller offers

The library's interactive cameras are built on the engine's own controller.
Its options are those every map and globe viewer has; none carries a
default taken from a product.

| option | does | known from |
|---|---|---|
| `drag`, `pinch`, `twist`, `tilt` | hold the ground under the finger, approach, turn, incline; each may be switched off or bounded | every touch map |
| `heading: free \| north \| course \| compass` | who sets the heading: the person, north up, the subject's direction of travel, the device's compass | the tracking modes of mobile map kits and of road navigation |
| `idle: { after_s, turn_deg_per_s }` | a slow turn when left alone | the auto-rotation of common orbit controls |
| `attitude: look` | the eye turns as the device is turned | device-orientation controls of the 3D web |
| `inertia`, `ease` | how a released gesture dies away | every touch map |

How a gesture takes the heading back from a law, and how it returns, are
parameters the author sets (`release`, `return`), with no default angle
written here.

### Keeping a subject in the picture

Two constraints, in their plain form. Both are textbook camera control
(the surveys of virtual camera control; the composition zones of game
cameras).

```yaml
camera:
  then: [ … ]
  clear:         { clearance_m: 60 }
  keep_visible:  { subject: { series: flight } }
  keep_in_zone:  { subject: { series: flight }, zone: { left: 0.2, right: 0.8, top: 0.15, bottom: 0.7 } }
```

- `keep_visible` moves the eye the least that keeps the line from the eye
  to the subject clear of the relief.
- `keep_in_zone` holds the subject's place on the picture inside a zone,
  insets honoured.
- A constraint that cannot be held is reported in `verdicts`; it never
  fails silently.

How finely the relief is tested, and anything stricter than this (per-eye
tests, zones that depend on other layers), is a `constraint` an author
supplies (section 5b), not a law of the language.

### Moves a host asks for

A person presses a button; the host does not rewrite the scene, it asks the
camera for a move. These are **actions**, the same set a tap uses
(section 10), available to every host as cheap calls and recorded like
patches, so a session replays.

| action | does | known from |
|---|---|---|
| `fly_to` | takes the eye to a place, a thing or a framing | the "fly to" of every web map and 3D globe library |
| `follow` / `release` | attaches the camera to a subject, or lets it go | the tracked entity of 3D globes, the tracking modes of mobile map kits |
| `frame` | holds named things in the picture, with a margin; `extent: growing` reframes as they grow | "fit bounds" |
| `go` | moves the scene's date to an instant or a chapter | a globe's clock and timeline |

`fly_to` says how it travels, with `by`:

- `glide` — the eye moves along the great circle at its height, the
  engine's existing flight between two views;
- `arc` — it rises, crosses and descends, so that the picture's apparent
  speed stays even over a long way (the smooth zoom-and-pan path of van
  Wijk and Nuij, 2003);
- `cut` — it is there at once.

With `by` left out the engine chooses from the distance, continuously.
`over_s` or a speed bounds it. An action interrupts inertia and is
interrupted by a touch; `clear` holds throughout.

```yaml
- { name: summits, kind: icon, from: { ref: peaks },
    on_tap: { fly_to: { frame: feature, by: arc, over_s: 3 } } }
```

A scene with no planned span at all is `camera: { hand: free, planned: … }`:
a free viewer is the smallest case of the same grammar, not a different
mode.

Open: whether a hand may be offered **during** a planned span without
ending it (a glance aside that springs back), written as `hand: look` with
`returns: true`.

## 10. What a tap does, how a scene is changed, and what the player reports

With the camera's hand in section 9, three things are left of interaction,
and none needs a part of its own.

- **Chapters are named instants**, in `time` (`chapters: { climb: 30,
  summit: 75 }`, in shown seconds or as scene dates). Spans, actions and
  hosts refer to them.
- **A tap is a layer's property.** A layer with `on_tap` gives an action
  from a closed set — `go` to a chapter, `show`, `hide` or `toggle` a layer,
  `hold`, `continue`, `frame` a thing — for the layer or for the feature
  touched. No expression, no script.

  ```yaml
  - { name: turnpoints, kind: icon, from: { ref: task }, on_tap: { go: { get: chapter } } }
  - { name: legend, kind: text, space: screen, on_tap: { toggle: city } }
  ```

- **Picking reports, the host decides.** A tap on a layer with `pick: true`
  is also reported to the host as `{ layer, feature, position }`; anything
  beyond the closed actions is the host's own code, outside the document.
- **A scene is changed by patches.** A running scene is not driven by calls;
  it is given a patch: a path into the document and a new value.
  `scene.patch("layers/towns/opacity", 0.4)`, `scene.patch("time/pace", 0)`.
  The engine validates the patched document and applies the difference.
  Every surface — Rust, Python, TypeScript, the tool server — speaks
  patches, so a change made anywhere is the same change, recorded and
  replayable.

### What the player reports

A host that cannot reach below the language must be told what it used to
compute itself. The player gives back, and a host may ask:

| report or query | gives | used for |
|---|---|---|
| `anchors` | each frame, for the layers that ask (`anchor: true`): the place on the picture of each feature, and whether the relief hides it | a host drawing its own platform labels exactly over the scene |
| `project`, `unproject` | a place to a point of the picture, and back to the ground | a host's own gestures and menus |
| `height` | the ground's height at a place, as drawn | placing data before a scene is written |
| `pick` | the layer and feature under a point | section 10's taps |
| `verdicts` | per frame: layers not yet at their level, fallbacks drawn | a quality gate before a film is kept |
| `clock` | shown time, scene time, the chapter | a host's own timeline |
| `credits` | the attributions in use now | the host's legal line |

The queries every map library offers complete the list:

| query | gives | known from |
|---|---|---|
| `visible` | the region of the ground in the picture, insets honoured | a map's "get bounds", a globe's view rectangle |
| `ready` | whether the picture has reached its level | a map's "loaded", a tileset's "all tiles loaded" |
| `hidden` | whether the relief hides a place from the eye, asked on demand | a globe's horizon occluder and depth test |
| `height` along a line | heights sampled along a path, asynchronously, loaded inside the budget | terrain sampling of globes and maps; an elevation profile |

| `light` | the `light` value of section 4 at a place and an instant, or sampled along a series | hours of sun on a route; when a slope falls into shade |
| `aligns` | the instants, in a span of time, when a body stands in the direction of one place seen from another, within a tolerance | the Moon rising behind a summit; used by planners of photographs for decades |

`light` and `aligns` draw nothing: a host may ask them of a compiled scene
with no surface at all.

Reports are values, with the same digest discipline as the scene. They are
the only thing that flows from the player to the host besides the picture.

### Inserts

An insert is something shown over the picture for a while: a photograph, a clip, a vector drawing, a title, a composed card.
It is not an edit made after the render. It is a layer and, when the world
must wait, a flat stretch of pace; so it is in the scene's digest and plays
on a phone as it does in a film.

```yaml
time:
  inserts:
    - { at: { scene: "2026-06-21T14:31:00Z" }, for_s: 3, world: holds,
        show: { picture: { ref: summit-photo }, fit: contain },
        enter: { fade_s: 0.4 }, leave: { fade_s: 0.4 } }
    - { at: { chapter: climb }, for_s: 4, world: runs,
        show: { drawing: { ref: climb-profile }, place: { right: 0.04, bottom: 0.06, height_ln: 180 },
                draw_on_s: 1.5 } }                       # the strokes appear in order
    - { at: { shown: 0 }, for_s: 2.5, world: holds,
        show: { card: { use: cards.title, with: { title: "Aiguille du Midi", date: { get: day } } } } }
```

| an insert shows | from | notes |
|---|---|---|
| `picture` | an `image` source | fitted, cropped or placed; a slow move across it is `{ from: …, to: … }` on its frame |
| `clip` | a `clip` source | its length may set `for_s`; its own sound is the host's to mix |
| `drawing` | a `drawing` source (vector) | scaled without loss at any size; colours overridable; may be drawn on stroke by stroke |
| `text` | a string with bound fields, a `font` source | |
| `card` | a composition of the four above, a part with parameters | titles, captions |
| `model` | a 3D object before the camera | an animated logo |

Common to all: where on the picture (`place`, in fractions and lines), how
it enters and leaves (fade, slide, scale, draw-on, each a shown-time
expression), whether the world `holds` or `runs` meanwhile, and whether the
camera keeps moving (`camera: runs`, the default) or stills.

`inserts` is shorthand, expanded at validation into what it means: a layer
of that kind in `screen` (or `camera`) space, visible over a span of shown
time, and, with `world: holds`, a flat stretch in `pace` at that instant.
Written by hand the long way, it is the same scene with the same digest.
Everything an insert can show, a permanent layer can show too: a logo in a
corner for the whole film is the same `drawing`, without `at` or `for_s`.

## 11. Four surfaces, one model

The model is Rust types with serde; the JSON Schema is emitted from them.
Each surface is the model plus the idiom of its language.

| surface | what it is | how it is kept true |
|---|---|---|
| Rust | the model's types and a builder | it is the model |
| Python | a package: expressions with operators, layers as objects, `compile`, `still`, a table source from a data frame | bound to the Rust model; no rule re-implemented |
| TypeScript | a package: types generated from the schema, a builder, `play` and `patch` in a page | generated; the engine validates in the page's worker |
| tool server | tools a model calls | its inputs are the schema; its work is the model's |

The same scene in three of them:

```python
flight  = series("flight")
subject = flight.smooth(1.5)
scene = Scene(
    time   = Time(at="2026-06-21T19:42:00Z", pace=30),
    atmosphere = looks.alpine_evening.with_(clarity=0.8),
    layers = [imagery("aerial"),
              trail(flight, width_px=3, colour=scale(get("climb_ms"), [-3, 0, 3], BLUE_WHITE_RED)),
              model("glider", along=flight)],
    camera = follow(subject, heading=bearing(subject, centre(flight)).pursue(60, 30),
                    pitch_deg=45, distance_m=3500).clear(60),
)
report = scene.compile()        # refusals, measures
image  = scene.still(at=42)
```

```ts
const flight = series("flight");
const scene = defineScene({
  time:   { at: "2026-06-21T19:42:00Z", pace: 30 },
  atmosphere: { use: looks.alpineEvening, clarity: 0.8 },
  layers: [imagery("aerial"), trail(flight, { width_px: 3 }), model("glider", { along: flight })],
  camera: follow(smooth(flight, 1.5), { pitch_deg: 45, distance_m: 3500 }),
});
const view = await play(canvas, scene);
view.patch("layers/glider/visible", false);
```

**The tool server.** A model writes a scene the way an author does: it emits
a document, is told what is wrong, and looks at a picture.

| tool | gives |
|---|---|
| `describe` | the catalogue: operators, layer kinds, actions, each with its arguments and one example |
| `validate` | refusals, each naming the node, the rule and the bound |
| `compile` | the measures of the camera, what the scene needs of a host, an estimate of what it loads |
| `still` | one picture at a time |
| `patch` | the same change a host would make, with the refusals of the result |
| `examples` | the library documents, as resources |

A refusal is written to be acted on: *"layers/population/height_m: `get:
inhabitant` — the source `towns` has no column `inhabitant`; it has
`inhabitants`."* That sentence is the same on every surface, because it comes
from the model.

Open: where the tool server runs (beside a viewer, or headless with the
film's renderer for `still`), and how it is given sources it may read.

## 12. A host cannot go beyond the language

The engine has hosts that make films, phone applications and web pages.
Today such a host reaches far below any scene vocabulary: it builds the
traversal's view state itself, calls the camera's path functions one by one,
implements the film's overlay trait and makes every mesh again each frame,
reads the atmosphere's frame light to dim its own colours, drives the bake
and the selection. Each of those is a place where two hosts draw the same
thing differently, and where a change in the engine breaks a host.

The language ends that. For everything that **describes or plays a scene**,
a host has the document, patches, and what the player reports back. Nothing
else is public to it.

### What a host may do

| a host may | through |
|---|---|
| state a scene | a document |
| change a running scene | a patch |
| give data the engine cannot fetch itself | a `host` source: bytes, features or rows under a name |
| resolve a credential a source names | the credential resolver |
| learn what happened | reports: the compiled scene's measures, picks, the clock, chapters reached, refusals |
| choose the device's side | backend, surface, the budget's envelope, telemetry, its own interface |

### What a host may no longer do

| today | becomes |
|---|---|
| make overlay meshes itself, each frame | layers; a shape the catalogue lacks is added to the catalogue |
| call path functions and assemble a camera | a camera expression; a missing operator is added to the algebra |
| build a view state, a traversal, a selection | nothing: the player's work |
| read the frame's light or air to restyle its own drawing | `lit` and `air` on a layer |
| register a drawing callback that reaches the renderer | a `layer` module or traced layer that returns geometry (section 5b), or a host's extension whose geometry or picture pass the engine draws (`extensions.md`) |
| hand the film its own order of what enters each frame | a scene, sampled |

An author's own code is not a way around this. It comes by the three
roads of section 5b, and on each it meets the language's interface: a
traced function is the algebra, sampled data is data, and a module is
called with the language's values and returns them. A custom layer returns
geometry and the engine draws it. What a host may not do is draw by itself
inside the engine's frame, read the engine's internals, or decide what is
loaded. A host's extension does none of the three: its geometry is drawn by
the engine, and its picture pass is a function the engine calls inside a
pass it owns (the fence below).

### The exceptions, and their fences

`beside` (section 8) lets a browser page's own layer framework draw at a
place in the order. It exists for interoperation with existing web
visualisations, it is a browser capability a document must declare in
`needs`, and it gives that framework a view and a depth — not the engine's
internals. A film, a phone and a headset do not have it, so a scene that
must play everywhere cannot depend on it.

A host's extension (`extensions.md`) is the second door, fenced
differently: it runs inside the engine on every host, film included, and
is declared in the document like everything else (in `define`, used as a
layer of `kind: extension`), so a host that lacks it refuses the scene and
names it. What it may contribute is a closed list — geometry the engine
places and draws, and a picture pass: one WGSL function under a stated
profile, which the engine checks when the extension is registered, calls
for each pixel in a slot it owns (after what stands in the air, before what
is over it, before the local tone), and composes over the picture. It
records no GPU command, creates no GPU object, binds nothing, writes no
depth, reads no internals and decides nothing of what is loaded; every byte
it uses is the engine's to create and to charge, and a film fails a frame
on which it is not ready.

### How it is enforced

A rule that is only written is not held. Four mechanisms, in the plan's
lots:

1. **Two crates are the interface**: the scene model, and the player (one
   per kind of host: interactive, film, export). A host depends on those and
   on nothing below.
2. **The crates below stop being an interface.** Their items a host used are
   made private or moved behind the player as each lot lands (the plan's
   rule: a lot lands with its removal). What remains public below is public
   to the engine's own crates only, and marked so.
3. **A census in the checks.** The public interface of the two crates is
   recorded; a change to it is a reviewed change. A second census lists
   every public item of the crates below that is not used by the engine
   itself: it must reach zero for scene-stating items by version 1.
4. **A conformance suite a host runs.** A host proves it plays the
   reference documents; it has nothing else to prove, because it has no
   other way in.

### What is not a scene, and where a scene must still be the input

Serving tiles, storing them, running a render farm, encoding and joining
video, and the mathematics of the globe are not described by a scene. They
stay public, each as its own contract: the tile server and its catalogue,
the repository and stores, the fetchers and the source traits a provider
implements, the farm's job and run store, the encoder's hand-off, and a
small crate of geodesy and ephemerides.

Two of the pipeline's steps, though, are where a host restates a scene
outside any document today, and they are the real leaks:

| today a host hands | to | which restates |
|---|---|---|
| poses, frame by frame | the bake | the camera |
| layer names and asset numbers | the pack's content | the sources |
| a look, a sky, an air — even a sun | the render's specification | `sky`, `atmosphere`, `look` |
| meshes, a light and a sea, each frame | the film's overlay trait | `layers`, and again the sky |
| view states built by hand | the selection's calibration | the camera and the ground |

So **the bake and the render take a compiled scene, and nothing that a
scene says.** What they take besides is the player's own, and is not scene
content:

```yaml
play:                      # given to a player, never part of a scene's digest
  size: [3840, 2160]
  per_second: 60
  eyes: stereo             # mono, stereo, or a spatial layout
  range: { from_s: 120, to_s: 180 }      # a chunk; chunks of one scene join exactly
  quality: film
```

The same scene with two `play` blocks is the same scene, drawn twice. The
chunk law — any split of the shown time renders the same pictures as the
whole — is a property of the player, tested there.

## 13. What a host does with a document

`validate → resolve → compile → play`, as in the proposal, with three
precisions.

- **Capabilities.** A document lists what it needs; a host lists what it
  has. A host that lacks something refuses, and names it. It never draws
  something else instead.
- **The budget.** The compiled scene tells the budget what may be asked for
  (its sources and layers), the views to come (the camera at `now + τ`), and
  what else holds memory (a layer's typed arrays, a model's meshes and
  textures). A layer registers what it holds; none is outside the budget.
- **Determinism.** The same document, the same sources and the same instant
  give the same compiled values on every target, wasm included. A document
  has a digest; a film names itself by it.

**Versions.** `scene: 0` until the language is frozen: a host accepts exactly
the versions it knows and refuses others. From version 1, a minor version
only adds; a host plays a document of its major version whose `needs` it
meets, and a document never relies on a host ignoring what it does not know.

### What a host owns: the surface, the lifecycle, the device

A host gives the player a surface to draw on and tells it what happens to
the device. It configures none of the engine.

- **Lifecycle calls**: the surface appeared, resized, went away; the
  application went to the background; the system warned of memory or of
  heat. The player answers each by its own means (it releases, it draws
  less often). A host does not tune the budget.
- **A device profile is the player's**: the graphics backend, the driver
  workarounds and the memory envelope are derived live by the player from
  the device, never set by the host.
- **Credentials** reach providers through a resolver the host registers
  (section 6); nothing else of fetching is the host's.

### Drawing less when frames run late

Section 13 says a host never silently draws something else. An interactive
device must still be allowed to draw less when frames run late — dynamic
resolution and adaptive detail are what every real-time engine does. The
two are reconciled by the scene saying what may be given up:

```yaml
atmosphere: { accept: [full, reduced, off] }
layers:
  - { name: city, kind: tileset, accept: [full, coarse, hidden] }
```

The player moves along `accept` by a continuous law, never on a threshold
that flickers, and reports where it stands in `verdicts`. A film render
never steps down. A part with no `accept` is drawn whole. What `reduced`
means for each part is the engine's to define and document, part by part.

## 14. What the language does not do

- Run code that a scene did not declare, or give code anything but the
  language's own interface.
- Hold credentials.
- Address the graphics budget.
- Describe the host's own interface: its menus, its buttons, its pages.
- Replace the baked forms: a pack and a tape stay what a film and a recorder
  write. A document is what they are made from.

## 15. Open decisions, gathered

1. Where the model lives: a new crate above the camera and planetary crates.
2. Imports resolved by the host, or flattened by the authoring tool.
3. `select` as an operator, or `match` only.
4. The columnar encoding of `features` and `series`, and the tiling threshold.
5. The sea as a layer (this design: it is drawn, ordered and can be hidden)
   and the towns' lights in the atmosphere or as a layer.
6. Several imagery layers drawn together, with an order and an opacity.
7. Aggregation layers on the GPU or the CPU.
8. The depth buffer offered to a `host` layer, and on which hosts.
9. Where the tool server runs.
10. Whether a pose carries roll.
11. The soundtrack: outside the scene (this design), or a part of it.
12. Whether `beside` is worth being the one exception to rule 6.

## 15b. Where this design may take its ideas from

From the OGC standard, from published work, from the engine's own code and
documents, and from what its owner asks for. **Not from the code of a
product built on the engine.** Such a product is a test of the language —
can it be written above it without reaching below — never a source of its
vocabulary, its laws or its numbers. A capability a product has is, at
most, a question put to this design; the answer is designed here, afresh,
or left to that product.

## 16. What this design rests on, and what it has not read

Read: the proposal; the overlay crate's public types (`OverlayMesh` and its
four settings); the film's `Look` fields; the planetary `Sources` contract;
the web package's declared options.

Not read: the bodies of the camera's path functions; the overlay
tessellation each host does today; the 3D Tiles decoder; the tape's session
format; the handheld hosts. The layer catalogue has not been checked kind by
kind against the engine's renderers: `grid`, `arc` and `model` are new work
in full, and their cost is unknown.
