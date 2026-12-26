<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# What composed films ask of the scene language

A list of needs. Nothing here is implemented.

A host makes films without a recording: a route or a flown line, a camera
set at a few passages, a day of light, maps laid over the ground, names and
titles. It has now made a series of them, in a plan format of its own plus a
set of switches outside that format. This note compares what those films
use with the language, so that the plan can end as a scene document and the
switches can disappear.

It continues `keyed-flyover-in-the-scene-language.md` (#716), which asks six
things. They are not repeated: section 1 says which films need them. What
follows is what the later films added.

The compared state is `main` at efe9a542: version 0 as `tuile-scene` reads
it, and `scene-language-design.md` for what is designed and not read yet.
The syntax below is a proposal in the design's style; the need matters more
than the spelling.

## 0. Summary

**Blocks a film**: a film already made cannot be written, or comes out
visibly different. **Useful**: there is a way round, at a cost.

| | need | today | breaks version 0 | priority |
|---|---|---|---|---|
| 1 | a camera that passes its keys without stopping at each | linear only in version 0; one `ease` per list in the design | no | blocks |
| 2 | an ending that slows to rest, everything together | no form | no | blocks |
| 3 | an eye that stays in place and turns | one constant pose in version 0; "keys of poses" in the design | no | blocks |
| 4 | a gaze above the subject, without moving the eye | `offset` is named, its arguments are not | no | blocks |
| 5 | a line whose heights are its own | `timed` reads heights from the ground | no | blocks |
| 6 | pictures laid over the photograph, with an opacity | open decision 6 of the design | the meaning of a second `imagery` layer | blocks |
| 7 | a tileset that stands on the ground instead of replacing it | version 0 says it takes the ground's place | no, if the default stays | blocks |
| 8 | the rest of the look: highlights, the air's grade, a photograph's own light | the engine has most of it, the document does not | no | blocks |
| 9 | ground and exposure that stay steady through a passage | the chunk law of S14 covers part | no | blocks |
| 10 | one scene for an upright and a wide picture | two documents | no | useful |
| 11 | the same film with and without its dressing | two documents, two renders | no | useful |
| 12 | a name held above its place by a stem | `text` has no leader | no | useful |
| 13 | altitudes over the sea | heights over the ellipsoid | no | useful |
| 14 | the date of a dated picture, written in the film | reported to the host only | no | useful |
| 15 | a cut or a dissolve between two passages | the camera can cut; the date and the picture cannot | no | useful |
| 16 | a place for an authoring tool's own data | unknown keys are refused | no | useful |

Order suggested: 1, 3 and 4 first. They belong to the camera algebra (S2,
S3) and are cheaper to settle before it is written than after. 6 and 7 are
decisions of meaning, better taken while version 0 has few documents.

## 1. What is already covered

Checked so as not to ask twice.

**Read by version 0 today.** The date with its zone and a constant pace; an
exposure stated along the film (`look.exposure_ev` with `keys`, on the shown
clock); contrast, saturation and constant white-balance gains; the relief,
one imagery layer and tilesets by address; credits per source.

**Asked in #716, and needed by these films.**

| #716 | needed for |
|---|---|
| 1, a line timed by stops | every film that follows a route |
| 2, a pace stated as dates | every film: one day in twenty seconds, or twenty minutes in fifty |
| 3 and 4, turns, and a turn from the current heading | a full turn from a summit |
| 5, `field_deg` | every film states its field, from 37° to 72°; one changes it on the way |
| 6, an ease per key; an event lasting a time of the film | every title, every name of a place |

**In the design, not built. Nothing new is asked.**

| what the films have | its form in the design | lot |
|---|---|---|
| the route drawn as it is travelled, or not drawn at all | a `trail` layer, or none; the series can lead the camera without being drawn | S13 |
| the camera's line smoothed more than the marker's | `smooth` with two constants on one series | S2 |
| ski runs, coloured by difficulty, in metres | `path`, draped, `width_m`, `match` on a column | S13 |
| a marker plate facing the eye, with a live figure, casting a shadow | `model` or `card` with `face: eye`, bound text, `shadow: casts` | S13b, S13e |
| the local time under a title | `format` with a zone | S13e |
| the snow of a chosen day | a `collection` source, `at` a date | S7c |
| the picture's size, rate and range | the `play` block | S14 |
| a fine relief inside a coarse one | #732, merged; the document names the result as one source | — |

**Left outside the scene, and right there.** Aerial lifts and other objects
of a host stay in the host's code: the extensions of #751 carry them, with
the grounded meshes of #747 to #749. The soundtrack too: our films get their
music when they are assembled, so open decision 11 can stay as the design
has it.

## 2. The camera

### (1) Passing a key without stopping

**The film.** A flight past a summit has a passage every half second to two
seconds, up to a hundred in one film. The camera must go through them at
speed.

**Today.** Linear keys change speed at once at every key: the picture jerks.
Eased keys come to rest at every key: the camera pumps.

**Proposal.** A third interpolation for `keys`: the speed carries through
the key, and the value never leaves the interval between two neighbours, so
a camera turning one way never swings back. A monotone cubic does this
(Fritsch and Carlson, 1980), the same curve #716 asks for an eased pace.

```yaml
distance_m: { keys: [[0, 1342], [2.5, 1206], [5, 1350], [7.5, 1282]], ease: pass }
```

A key with a dwell, or with its own ease (#716, 6), still comes to rest. For
an angle, each key is first unwrapped the short way from the one before, and
the curve is taken on the unwrapped numbers.

### (2) An ending that comes to rest

**The film.** A film that ends at full speed on its last picture looks cut
short. Ours slow down over the last four seconds. The camera, the subject
and the sun must slow together: eased one by one, they drift apart.

**Proposal.** The authored clock itself slows, once, for everything that
reads it.

```yaml
time:
  settle_s: 4        # the last 4 s shown cover 2 s as authored; the film is 2 s longer
```

This is `retime` applied to the whole scene, with a constant deceleration.
The pace composes with it.

**Open.** Whether it should be an operator on the shown clock rather than a
key of `time`; and whether titles read the slowed clock or the plain one.
Ours read the plain one.

### (3) An eye that stays in place and turns

**The film.** The eye stands above a summit for a whole day, or makes a full
turn on the spot. It follows nothing.

**Today.** Version 0 has a constant `pose`. The design's next step is keys
of whole poses, which repeats the same eye in every key.

**Proposal.** The three fields of a pose are expressions.

```yaml
camera:
  pose:
    eye: { lon: 6.8872, lat: 45.8790, height_m: 4050 }
    heading_deg: { turn: { from_deg: 120, turns: 1, over_s: 20 } }     # #716, 3
    pitch_deg: { keys: [[0, 6], [20, 11]], ease: pass }
```

A document of version 0 stays valid: a constant is an expression.

### (4) A gaze above the subject

**The film.** The subject walks along a ridge. Looking straight at it puts
it in the middle with the ground filling the picture; the summit ahead is
out of frame. The camera looks at a point 100 to 350 m above the subject,
which lowers it in the picture. Nearly every film does this.

**Today.** `pitch_deg` and `distance_m` place the eye and aim it at the
subject. Changing the pitch moves the eye. `offset` appears in the list of
operators, without its arguments.

**Proposal.** `follow` takes an optional gaze, and `offset` states its frame.

```yaml
follow:
  subject:    { series: walk }
  heading:    250
  pitch_deg:  21
  distance_m: 1030
  look_at:    { offset: { of: subject, up_m: 210 } }     # the subject when left out
```

`offset` takes `up_m` along the vertical, `east_m` and `north_m`, or
`ahead_m` and `right_m` against the camera's heading.

### (5) A line whose heights are its own

**The film.** The camera follows a line flown through the air, past a face,
or a line that leaves the ground at a col and lands on a summit.

**Today.** Heights of a `timed` line are read from the ground as drawn.

**Proposal.** The line says what its heights are, for the whole of it or by
stretch.

```yaml
define:
  flight:
    timed:
      of:
        line: [[6.30, 45.00, 3150], [6.31, 45.01, 3420], [6.32, 45.01]]
        heights:
          - { until: 0.7, are: ellipsoid }       # metres as written
          - { are: ground }                      # draped; the third number may be left out
      stops: [[0, "2026-11-05T10:45:00+01:00"], [1, "2026-11-05T11:20:00+01:00"]]
```

`above_ground` is the third value, for a line at a fixed height over the
relief. `ground` stays the default of a line without heights.

## 3. What lies on the ground

### (6) Pictures laid over the photograph

**The film.** Over the aerial photograph, in order: the snow of a day,
transparent where there is none; then a slope map or avalanche terrain, at
60 %, coming up in 0.6 s, staying six seconds, and going.

**Today.** Several imagery layers drawn together, with an order and an
opacity, is open decision 6 of the design. Version 0 refuses an opacity.

**Proposal.** Imagery layers stack in the order of `layers`, each composed
over the ones before.

```yaml
layers:
  - { name: photograph, kind: imagery, from: { catalogue: aerial } }
  - { name: snow,       kind: imagery, from: { catalogue: snow-day } }
  - name: slopes
    kind: imagery
    from: { catalogue: slope-angle }
    opacity: 0.6
    visible: { from: { shown: 8.4 }, for_s: 5.8, fade_s: 0.6 }
```

Three points of meaning go with it.

- **The clock.** A layer in the world reads the scene's clock. At 500 scene
  seconds a shown second, a fade of 0.6 s of film cannot be written
  sensibly. #716 (6) asks for `visible` as an event on the shown clock;
  `fade_s` completes it.
- **Transparent is not missing.** Where the layer has no data, the
  photograph shows. Where its tile has not arrived, the photograph also
  shows, but the frame is not finished: `ready` is false, and a film waits.
- **The first layer keeps the ground's rule.** Never black. A layer above it
  may be late without leaving a hole.

### (7) A tileset that stands on the ground

**The film.** Two kinds of 3D Tiles are used. A mesh of a rock face replaces
the relief. Trees and buildings alone stand on it, and the ground between
them must stay as fine as elsewhere.

**Today.** The crate describes a `tileset` layer as one that takes the
ground's place where it has content. The engine knows both:
`SourceOptions::covers_ground` in `tuile-core`. When it is set, the ground
underneath is refined eight times coarser, which is right for the first kind
and wrong for the second.

**Proposal.** The layer says which one it is.

```yaml
- { name: face,  kind: tileset, from: { url: "https://tiles.example/face/tileset.json" },  ground: replaced }
- { name: trees, kind: tileset, from: { url: "https://tiles.example/trees/tileset.json" }, ground: kept }
```

`replaced` stays the default, so no document changes meaning.

## 4. The picture

### (8) The rest of the look

**The film.** Snow at noon must not clip to flat white; a sky must stay blue
when the exposure is lowered for the snow; an aerial photograph must not be
lit twice.

**Today.** The engine's `SkyLook` has `highlight_knee`, `air_ev`,
`air_saturation` and `air_veil`. The document has none of them. Its README
lists the calibrated defaults' `[look]` keys as not in this version. The
three numbers of the air are read by the viewer, not by a film's passes.

**Proposal.**

```yaml
look:
  exposure_ev: { keys: [[0, 0.4], [6, -0.3]] }     # read today
  white_balance: { keys: [[0, [1.04, 1.0, 0.95]], [6, [1, 1, 1]]] }
  highlight_knee: 0.6
  air: { ev: 0.5, saturation: 1.1, veil: 0.3 }     # the sky and the veil, not the ground
layers:
  - { name: photograph, kind: imagery, from: { catalogue: aerial }, light: baked }
```

- `white_balance` becomes an expression, like its neighbours: dawn and noon
  do not take the same gains.
- `light: baked | reflectance` belongs to the picture, not to the look: one
  scene may hold both kinds. #717 draws the first; the catalogue's capture
  record would be a natural place for its default.
- A film honours the same keys as the viewer, or refuses them.

### (9) Steady ground, steady exposure

**The film.** A long film is rendered in parts and joined. Two faults were
seen at the joins and inside the parts: a rock face changing its detail in
one frame, and the brightness stepping between two parts.

**Causes.** The first is a level swapped while in plain view. The second is
the exposure: the viewer meters the light over the height of the surface
loaded under the eye, so it depends on what is loaded.

**What is asked.** Mostly laws for the player, beside the chunk law of S14:

- what a frame shows depends on the scene and its instant, never on what was
  loaded before. Exposure is included;
- in a film, a level is not swapped in plain view in one frame. Either the
  finest level a passage needs is held through it, or the swap is spread;
- the height the light is metered over can be stated.

```yaml
look:
  exposure_ev: { auto: { metered_over_m: 2400, ev: 0.3 } }
```

The key alone would remove the second fault. The laws matter more.

## 5. One scene, several films

### (10) Upright and wide

**The film.** Each film may be delivered upright and wide. The route, the
clocks and the layers are the same. The field differs (68° upright, 46°
wide), and so does the place of each title: an upright film is watched under
an interface that covers its top and its lower right.

**Today.** Two documents, which drift. It happened: the two plans of one film
state different hours of the day.

**Proposal.** A closed choice on the picture's shape, usable wherever a
constant is.

```yaml
camera:
  field_deg: { by_shape: { upright: 68, wide: 46 } }
layers:
  - name: title
    kind: text
    space: screen
    place: { by_shape: { upright: { left: 0.06, top: 0.212 }, wide: { left: 0.05, top: 0.125 } } }
```

The covered part of the picture may instead come from `play`, as the insets
the design already has for a host's interface. Both are useful: insets move
what would be covered, `by_shape` changes a composition.

### (11) With and without the dressing

**The film.** Every film is delivered twice: with its mark in the corner,
and without.

**Today.** Two documents, two digests, and the ground rendered twice for a
corner of the picture.

**Proposal.** `play` lists its outputs, each free to leave named layers out.
Layers in `screen` space are composed last, so the scene is drawn once.

```yaml
play:
  size: [1080, 1920]
  per_second: 30
  outputs:
    - { name: marked }
    - { name: plain, without: [mark] }
```

The scene's digest is unchanged; an output is named by the scene, the block
and its own name. Only `screen` layers may be left out this way.

## 6. Names and figures

### (12) A name on a stem

**The film.** A pass across the valley is named by a label above it, joined
to the ground by a thin line. Two passes close together in the picture take
stems of different lengths.

**Proposal.** A leader on `text` and `icon`, in lines of the picture.

```yaml
- name: passes
  kind: text
  from: { ref: passes }
  text: "{name}\n{elevation} m"
  leader: { height_ln: { get: stem }, width_ln: 1.2, colour: "#ffffff" }
```

The foot stands on the ground as drawn. When the relief hides the foot, the
name goes with it.

### (13) Altitudes over the sea

**The film.** A marker shows the altitude of the subject as it climbs. The
scene's heights are over the ellipsoid, about 50 m off in the Alps. People
know the summit's published figure.

**Proposal.** A height read for a text says what it is above. #733 brings
the geoid that this needs.

```yaml
text: { format: { of: { height: { at: { series: walk }, above: sea } }, unit: m, decimals: 0 } }
```

### (14) The day a picture shows

**The film.** The snow is that of a satellite pass, often some days before
the film's date. The film says so on the picture.

**Today.** The acquisition chosen is reported with the credits, to the host.

**Proposal.** The layer gives it as a value (section 4b of the design), so a
text can read it.

```yaml
text: { format: { of: { snow: acquired }, date: "d MMMM yyyy", locale: en } }
```

## 7. Joining and authoring

### (15) A cut, a dissolve

**The film.** Two passages in one film: the approach in the morning, the
summit at dusk. They are joined by a cut or by half a second of dissolve.

**Today.** `blend` moves the eye from one span to the next, which is not
what is wanted between two distant places. The date cannot jump back.

**Proposal.** Two joins between spans, and a span that may state its date.

```yaml
camera:
  then:
    - { use: approach, until: 14 }
    - { dissolve: { over_s: 0.5 } }                          # or: cut
    - { use: summit, at: "2026-06-21T21:10:00+02:00" }
```

A dissolve draws two views for its length. An interactive host may play it
as a cut, if the scene accepts it. Assembling outside remains possible,
which is why this is not blocking.

### (16) A place for the authoring tool

**The film.** An editor keeps what no player needs: the points a person
placed before the line was routed along paths, and how each stretch was
made. Without them, a saved scene cannot be edited again.

**Today.** Unknown keys are refused, rightly. YAML comments are lost in JSON.

**Proposal.** One key at the root, never read by a player and outside the
digest.

```yaml
authoring:
  example.editor: { control: [[6.208, 45.837], [6.265, 45.845]], routed: foot }
```

## 8. Questions only the owner can answer

1. **#716 was sent back asking for the implementation.** Should code follow
   for its six points, and in which order against S1 to S5? Items 1, 3 and 4
   here touch the same types, and could come with it or after it.
2. **A second imagery layer (6).** Is the stack the intended meaning, and
   does `opacity` on it belong to version 0 or wait for S13?
3. **The shown clock in the world (6).** Is an event with a duration and a
   fade acceptable as the one exception, or should a layer name its clock?
4. **Slowing to rest (2).** A key of `time`, or `retime` on the whole scene?
5. **Steady ground (9).** Is it a law of the player, tested in S14, or
   something an author may ask for by passage?
6. **Several shapes (10).** A choice inside one document, or a small
   document importing a shared one?
7. **Outputs (11).** Does leaving a `screen` layer out belong to `play`?
8. **Cast shadows of the relief.** Our films always have them, and version 0
   does not mention them. Does `look.ground: lit` include them?

## 9. What this rests on, and what it has not checked

Read: `scene-language-design.md`, `scene-document-plan.md`, the camera part
of `scene-document-and-camera-algebra.md`, the README of `tuile-scene` with
its `look`, `expr`, `camera` and `source` modules, `SkyLook` in
`tuile-atmosphere`, `cover.rs` in `tuile-core`, the design of #751, and the
plans of twenty films and test shots.

Not checked: no document above was run through the crate, since most use
forms it refuses. The cost of a dissolve, of several outputs and of stacked
imagery in the graphics budget is unknown. The two faults of (9) were seen
in films taken from the interactive viewer, not from the film renderer,
which may already be free of them.
