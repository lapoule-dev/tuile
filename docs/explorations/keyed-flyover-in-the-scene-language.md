<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# A keyed flyover, written in the scene language

A worked case and what it asks of the design. Nothing here is implemented.
It takes one film a person composes without any recording — a route drawn on
a map, a few passages along it, a camera set at each — writes it in the
language of `scene-language-design.md`, and lists the places where the
design has no word for it, or two readings. Six are found. Each comes with a
proposal and what stays open.

The case is not invented for the argument: it is the plan an editor of
flyovers produces today, outside this repository, in a format of its own.
That format repeats part of the scene document. The purpose of this note is
to let it end as a scene document, and to say what the document must hold
for that.

## 1. The case

A person who has no track wants a film of a place.

1. They draw a **route** on a map: a line, snapped to paths or free. It has
   no times.
2. They place **passages** along it. A passage is a keyframe an author can
   reason about, and it states four things at once:
   - **where**: a fraction of the route's length;
   - **when, in the world**: a date with its zone. The sun and the shadows
     follow it;
   - **when, in the film**: a second of picture, and a **hold**: seconds
     during which the subject stays at this place while the world's clock
     goes on;
   - **the camera there**: a height above the place and a distance behind
     it, the field of view, and who sets the heading — the route's course, a
     fixed bearing, or a turn at so many degrees a second.
   Each passage also says how the next one is reached: eased, linear, or
   held and cut.
3. They name a few **places** on the route (a summit and its elevation).
   Each name is shown in the film as the subject passes it.
4. They ask for the film: the route drawn as it is travelled, the names, the
   shadows at the world's date.

The film used below, in full:

| passage | where | world (Europe/Paris, 2026-06-21) | film | hold | height / back | field | heading |
|---|---|---|---|---|---|---|---|
| 1 | 0 | 06:30 | 0 s | 0 s | 600 m / 1200 m | 50° | the course |
| 2 | 0.45 | 07:30 | 8 s | 2 s | 500 m / 900 m | 50° | the course |
| 3 | 0.60 | 09:00 | 14 s | 4 s | 900 m / 300 m | 45° | turns at 8°/s, from where it was |
| 4 | 1 | 11:00 | 24 s | 0 s | 1500 m / 2500 m | 55° | 250°, fixed |

The route is 4.5 km, from a lake shore at 494 m to a ridge at 1685 m, 61
points. One named place, at 0.55 of the route, with its elevation.

What makes the case worth writing down is the passage itself. It ties the
two clocks of section 7 **and** a place together at one instant. The design
gives each of the three a home; it does not yet say how an author states
them together, and two of the three homes are missing a form.

## 2. The case in the language as designed

Everything below is the design's own vocabulary except the lines marked
`# (n)`, which are the six points of section 3. One spelling is shortened:
`course` stands for the bearing of the series' velocity, which the algebra
writes with `bearing` and `velocity`.

```yaml
scene: 1
define:
  route: { inline: { line: [[6.208, 45.837], … , [6.265, 45.845]] } }
  walk:
    timed:
      of: { ref: route }
      stops:                                              # (1)
        - [0,    "2026-06-21T06:30:00+02:00"]
        - [0.45, "2026-06-21T07:30:00+02:00"]
        - [0.45, "2026-06-21T07:52:30+02:00"]             # the hold of passage 2
        - [0.60, "2026-06-21T09:00:00+02:00"]
        - [0.60, "2026-06-21T09:48:00+02:00"]             # the hold of passage 3
        - [1,    "2026-06-21T11:00:00+02:00"]
  summit: { inline: { lon: 6.239, lat: 45.841, name: "La Tournette", elevation_m: 2351 } }

time:
  at: "2026-06-21T06:30:00+02:00"
  pace: { keys: [[0, 0], [8, 3600], [14, 9000], [24, 16200]] }      # (2)
  chapters: { p1: 0, p2: 8, p3: 14, p4: 24 }

camera:
  then:
    - follow:
        subject:    { series: walk }
        heading:    { course: walk }
        pitch_deg:  { keys: [[0, 26.6], [8, 29.1], [14, 71.6]], ease: smooth }
        distance_m: { keys: [[0, 1342], [8, 1030], [14, 949]],  ease: smooth }
      until: p3
    - follow:
        subject:    { series: walk }
        heading:    { turn: { rate_deg_s: 8 } }                      # (3) (4)
        pitch_deg:  { keys: [[14, 71.6], [24, 31.0]], ease: smooth }
        distance_m: { keys: [[14, 949],  [24, 2915]], ease: smooth }
      until: p4
  field_deg: { keys: [[0, 50], [8, 50], [14, 45], [24, 55]] }        # (5)
  clear: { clearance_m: 60 }
  blend_s: 2

layers:
  - { name: way,   kind: trail, from: { ref: walk }, width_px: 4 }
  - { name: names, kind: text,  from: { ref: summit },
      text: { get: name }, visible: { near: walk, for_s: 3 } }       # (6)
```

Three things the editor holds are deliberately absent, because the design
already places them elsewhere and nothing new is asked:

- the picture's size and rate, which belong to the `play` block of a render
  (lot S14);
- a mark in a corner and a closing title, which are `picture` and `card`
  layers on the screen (lot S13e);
- the height and the distance behind, which are the same two numbers as
  `pitch_deg` and `distance_m` (26.6° and 1342 m for 600 m and 1200 m). An
  authoring surface converts; the language need not carry both.

## 3. What the case asks

### (1) A line given times by the author's own stops

**As designed.** `timed` turns a line into a series by a published law of
progress: `constant`, `naismith`, `tobler`, `munter`, or a scalar signal of
the author's. One `start` or one `arrive` anchors it.

**What the case has.** No law. The author says where the subject is at
certain dates, and that it stands still between two of them. A law cannot
say "stand at the col from 07:30 to 07:52"; a `scale` cannot either.

**Proposal.** A second form of `timed`, exclusive with `law`:

```yaml
timed: { of: { ref: route }, stops: [[where, date], …] }
```

- `where` is a fraction of the line's length, or `{ m: … }` along it; it
  never decreases. Dates strictly increase.
- Two consecutive stops at the same `where` are a **dwell**: the series
  holds its place over that interval.
- Between two stops at different places the progress is linear in distance,
  unless `between: <law>` asks a law to share out that interval's duration
  (Tobler between the col and the summit, but arriving at the stated time).
- The first and the last stop replace `start` and `arrive`.

The result is a `series` like any other, covered by the digest. A refusal
names the stop that goes backwards.

**Open.** Whether `between` is worth its place in a first version, or
whether linear progress is enough until a case asks for more.

### (2) A pace stated as dates, and a pace that cannot run backwards

**As designed.** `pace: { keys: [[shown_s, scene_s], …] }`; a flat stretch is
a hold of the world.

**What the case has.** Pairs of a shown second and a **date**. The editor
computes the elapsed seconds, which is harmless, but two readings remain.

- *A hold has two meanings.* In section 7 a hold is the world standing
  still while pictures go on. In the case the **subject** stands still while
  the world goes on (the sun moves over a summit for four seconds of film).
  The second is not a flat pace; it is the dwell of point (1). The design
  has both once (1) exists. It would help to name them apart where `pace`
  is described, since an author will ask for "a hold" and mean either.
- *An eased clock.* A clock must never decrease (`retime` asks for it). With
  `ease: smooth` on four keys of very different slopes — 450 scene seconds a
  shown second, then 900, then 720 — an interpolant that overshoots runs the
  world backwards for a few frames, and the sun with it.

**Proposal.** `pace.keys` accepts a date in place of elapsed seconds
(`[8, "2026-06-21T07:30:00+02:00"]`), as `chapters` already accepts either.
And the design states which interpolant an eased clock uses: one that
preserves monotonicity (Fritsch and Carlson, 1980), or a refusal that names
the key where the curve would turn back.

### (3) A heading that turns more than half a circle

**As designed.** An `angle` is "wrapped, interpolated the short way". The
library's `orbit` part is written with
`heading: { keys: [[0, 0], [over_s, 360 × turns]] }`.

**The two disagree.** Read as angles, 0 and 360 are the same heading and the
short way between them is no turn at all; one turn and a half is half a
turn. The orbit example only works if those keys are plain numbers that
become an angle afterwards.

**Proposal.** Say it in the grammar rather than leave it to the reading:

- keys of an `angle` interpolate the short way, as designed;
- a turn is written as what it is, a rate or a count:
  `{ turn: { from_deg: 120, rate_deg_s: 8 } }` or
  `{ turn: { from_deg: 120, turns: 1.5, over_s: 20 } }`, an unwrapped scalar
  converted to an angle once, at the end.

The orbit part then takes `turn`, and law 9 (same bits everywhere) has one
reading of it.

### (4) A span that starts from where the last one left the eye

**As designed.** Spans hand over by `blend_s`: "the next takes the eye from
wherever it was left".

**What the case has.** Passage 3 says "turn at 8°/s **from where the heading
was**". With a stated `from_deg`, the blend first swings the heading to that
bearing and then turns: two movements where the author asked for one. What is
wanted is the turn's own origin read from the previous span.

**Proposal.** `from_deg` left out of a `turn` means the heading at the
span's first instant, as the previous span gives it. More generally a leaf
`{ inherited: heading_deg }` (and `pitch_deg`, `distance_m`) readable inside
a span: the value the sequence had when the span began. It is a constant of
the compiled scene, so the digest and law 1 are unaffected.

**Open.** Whether this is the signal graph's `previous` (lot S8a) under
another name. It differs in that it is sampled once, at a span's start, not
one frame late.

### (5) A field of view that changes along the film

**As designed.** `camera.field_deg` is a value other parts may read. The
crate's first version states that a pose's field of view is not in it; the
open decisions list a pose's roll, not its field.

**What the case has.** A field per passage, eased with the rest: 50°, 45°
over the summit, 55° at the end.

**Proposal.** `field_deg` is a scalar signal of the camera on the shown
clock, beside `then`, not a component of `Pose`: `blend` then has nothing
new to define, and a hand's span keeps the planned field unless it offers a
zoom. Framing (`frame`, `keep_in_zone`) reads it. The measures gain the
field's rate, since a fast change of field sweeps the picture as a turn
does.

**Open.** Whether a host may bound it (a headset has one field).

### (6) An ease per interval, and a name shown as the subject passes

Two smaller points.

- **Ease.** `keys([(t, v)…], ease)` has one ease for the whole list. The
  case has one per passage, and `hold` among them (the value stays, then
  cuts). Proposal: a key may carry its own, `[t, v, ease]`, with `step` as
  an ease; the list's `ease` is the default.
- **A caption tied to a place, lasting a time of the film.** A name appears
  when the subject reaches a place and stays three seconds of picture
  whatever the pace. A layer in the world reads the scene's clock (section
  7), and its `visible` is an expression of that time: at 900 scene seconds a
  shown second, "three seconds" on that clock is one frame. Proposal:
  `visible` may also be an event of the scene with a duration on the shown
  clock — `visible: { near: <series>, within_m: …, for_s: 3 }` or
  `visible: { from: <chapter>, for_s: 3 }` — the one place where a
  world-space layer reads the other clock, stated as such.

## 4. What the case needs from the order of work

A keyed flyover rendered as a film uses a narrow path through the lots, and
none of the interactive ones.

| needed | lot | for |
|---|---|---|
| the camera as data: `follow`, keys, `then`, `blend`, `clear`, `retime` | S1 to S5 | section 2's `camera`, and a pace that varies |
| chapters, without the hand spans they arrive with | S10, in part | the passages as named instants |
| `timed`, with `stops` | S7c | the subject |
| `trail` and `text` | S13 | the route as travelled, the names |
| the render from a compiled scene | S14 | the film |

Not needed: the hand spans and input sources (the rest of S10, S10b, S11), tracing and
modules (S8b to S8d), the 3D layer kinds (S13b), patches (S13c).

A flyover is therefore a candidate for the **first complete film made from a
document alone**: it exercises both clocks, a moving subject, the camera
algebra and two layer kinds, with no recorded data to carry and no
interaction to specify. It would also give the tool server (S12) its first
whole task: "a flyover of this summit at dawn, fifteen seconds" is five tool
calls over section 2's vocabulary.

## 5. What this note does not ask

- No new part of the document. Every proposal is a form of a key the design
  already has.
- No default taken from the editor. The heights, eases and durations above
  are the author's; none becomes the engine's.
- No second format. The editor's own plan is an authoring model that should
  compile to a scene document and stop being read by anything else.

## 6. What this rests on, and what it has not read

Read: `scene-language-design.md` (sections 4, 7, 8 and 9),
`scene-document-and-camera-algebra.md` (the signals, the operators and the
laws), `scene-document-plan.md` (the lots), and the crate's README for what
its first version leaves out.

Not read: the camera crate's `path` functions that `follow` and `pursue`
lift, so the claim in (3) rests on the design's text ("interpolated the
short way"), not on the code; the film crates' chunk law, which (1) must
respect since a `timed` series is computed from the ground as drawn.

Not measured: nothing here was run. The figures of section 1 are the
editor's plan; the pitch and distance of section 2 are computed from them.
