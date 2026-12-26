<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# Extensions: what a host adds to the scene without teaching it to the engine

Status: **design** (2026-12-26), no code. Revised the same day after the
owner's decisions (section 9): the picture pass is accepted and the scene
design amended with it; a pass that reads the distance runs on WebGL2,
every WebGL2 device included, in its own lot before the mist is rebuilt
(section 4.6); the film is designed in from the contract up
(section 8); the mist is rebuilt from the contributor's code, piece by
piece (section 7.1).

The decision this document works out: Tuile gets one concept, the
**extension**, through which a host (a product built on Tuile) adds to the
scene something the engine does not know about, without that knowledge
entering the engine. Two first users, both to live outside Tuile, in the
host's own crates:

1. a **volumetric mist**: layers of a procedural medium, marched per pixel
   against the scene's depth and composed over the picture (#739, now
   closed unmerged; its branch `feat/volumetric-mist` is kept and its
   commits are also in #752);
2. **objects standing on the relief**, produced from a host's data: lines
   hung between supports, columns, stations. Their engine half is the draft
   stack #747, #748, #749 (`GroundedMesh`, `HeightReference`, `Placer` in
   `tuile-overlay`).

The mist is the reason the concept must exist: the cloud system will not
work this way in the long run, so the mist must not become engine code. The
objects are the reason it must not be a second mechanism beside the overlay
crate: their geometry is already a contract the engine places and draws.

A note on names. Names written in a sketch below (`tuile-extension`,
`Extension`, `Instance`, `Manifest`, `FrameContext`, `Readiness`, …) are
proposals. Every other type, function or file this text cites exists at
`origin/main` (7725888) or in the pull request named beside it.

---

## 0. Summary

**The concept in ten lines.**

1. An extension is a Rust value a host implements in its own crate and
   registers, statically linked, with the viewer and with the film. Never a
   dynamic library, never a script.
2. Its contract lives in a new leaf crate, `tuile-extension`, which depends
   on `tuile-overlay` and `glam` only: no `tuile-core`, no `wgpu`.
3. An extension declares a **manifest** (an identifier, a version, typed
   parameters, what it contributes) as data, and makes one **instance** per
   scene layer that uses it.
4. It contributes from a closed list: **geometry** in the world (overlay
   meshes and `GroundedMesh`es, which the engine places and draws), a
   **picture pass** (one WGSL function the engine calls per pixel inside a
   pass it owns), and the **resources** those two read (a declared uniform,
   declared textures that the engine creates).
5. Each frame the engine hands every instance the same inputs (scene time,
   evaluated parameters, the cyclopean camera in f64, the frame's light, the
   rows of the sources its layer names) and gets back its geometry, its
   uniform and whether it is **ready**. The film is the first case of the
   contract, not a later port: a frame whose extension is not ready fails,
   and what an extension draws is a function of the film's baked inputs.
6. The engine allocates every byte an extension uses, so every byte is
   charged to the graphics budget by construction; it measures every
   extension's cost and reports it by name.
7. One WGSL source runs on WebGPU, on WebGL2 and in the film's compute
   resolve, because the extension writes a function under a stated profile,
   never an entry point or a binding; the engine checks it with naga when it
   is registered.
8. WebGL2 is part of that promise: the scene distance a pass reads is a
   target the engine's own scene pass writes, in a float encoding or, where
   the device has no float target, an 8-bit one, so the mist draws on every
   WebGL2 device. No backend targeted today is left out; for one that
   genuinely cannot, the rule is refused with a reason, or given up and
   reported where the scene allows it, never left out in silence.
9. A scene declares an extension in `define`, by identifier and major
   version, and uses it as a layer of `kind: extension` with `use` and
   `with`; its parameters are the language's own values, so they can vary in
   time like everything else.
10. A host that does not have an extension a scene names refuses the scene
    and names the extension.

| contribution | the extension gives | the engine does | first user |
|---|---|---|---|
| geometry | `OverlayMesh`es and `GroundedMesh`es, by layer, when they change | places them on the ground it draws (`Placer`, #747), uploads, draws them with its depth, light, shadows and eyes | the objects on the relief |
| picture pass | a WGSL function `fn(coord, ray[, distance]) -> vec4f`, premultiplied | runs it once per output pixel and eye, in its slot, composes the result over the picture | the mist |
| uniform | declared fields (positions in f64, directions, scalars, records), written each frame | lays them out for every backend, narrows positions per eye, uploads | the mist |
| textures | declared size and format, and the bytes to upload once | creates, uploads, charges, binds, releases | none yet (a noise volume, a lookup table) |

What is deliberately not offered (section 3.5): replacing the ground's
shader, touching tile selection, the budget's decisions or the traversal,
recording GPU commands, reading back the picture, a compute stage, writing
depth, anything after the local tone.

---

## 1. What this changes in the scene design

The scene-language design (`docs/explorations/scene-language-design.md`)
already has a word close to this one, and two rules this decision amends.
They are stated here first, because the rest depends on them.

**Its "extension interfaces" are not this concept.** Section 5b lists
interfaces an author may implement (`scalar-signal`, `pose-signal`,
`layer`, `surface`, `medium`, `air`, `body`, …), by three roads: traced,
sampled, or a sandboxed WebAssembly module named by its digest. The model
already reads module declarations (`tuile_scene::brought::Module`,
`Interface`, `ParamType`), without running them. Those are pieces of a
scene an *author* brings. An extension, here, is something a *host* links:
it does not travel with the document, and a scene that names it plays only
on hosts built with it. To keep the two apart in prose: an author brings a
**module** (5b), a host registers an **extension** (this document). Where
an extension contributes geometry it answers the same question as a 5b
`layer` (data in, geometry out), and the two meet in section 6.5.

**Two rules move.** Section 5b says a host that links Rust may register a
native implementation of an interface, and that "native code gets no more
than a module does". Section 12 says what a host may not do is "draw by
itself inside the engine's frame". A picture pass is more than a module
gets, and it is drawing inside the frame. The owner accepted the amendment
(D2), and this pull request makes it in the scene design itself (its
sections 5b and 12 now say what follows). The fence that keeps it from
becoming the hole section 12 was written to close:

- an extension never records a GPU command, never creates a GPU object,
  never chooses a blend, a target or a pass: it gives a function, and the
  engine owns the pass, the bindings, the composition and the order;
- its function reads only what the contract hands it (section 3.2) and
  writes only its returned colour;
- the picture pass is an extension's contribution only. A 5b module never
  gets one: its code runs in a sandbox on the CPU, and per-pixel work stays
  the traced road there, as 5b says.

Section 12's table "What a host may no longer do" keeps every line. Two of
them gain a destination: "register a drawing callback that reaches the
renderer" becomes "register an extension whose geometry or picture pass the
engine draws"; "hand the film its own order of what enters each frame"
keeps its destination (a scene), and the film's per-frame host hooks that
#739 and #749 extend (`Overlays::mist`, `Overlays::grounded`) are what
extensions replace (section 8).

`beside` (section 8 of the design) stays what it is: a browser page's own
framework drawing at a place in the order, for interoperation, on one host
kind. An extension runs inside the engine on every host, film included.

---

## 2. What an extension is, in Rust

### 2.1 The starting position, tested

The starting position was: a Rust trait in a leaf crate, no dependency on
`tuile-core`, `wgpu`-free where possible, implemented by a host in its own
crate, registered with the viewer and the film, statically linked, never a
dynamic plugin, never a script. Each part holds, with three findings.

| part | holds? | what the code says |
|---|---|---|
| a trait in a leaf crate | yes | `tuile-overlay` is already that kind of leaf (data and arithmetic, `glam` and `bytemuck`, wasm-clean), and #747 keeps it a leaf: `tuile-core` comes to depend on it, not the reverse. The contract sits beside it. |
| no `tuile-core` | yes | nothing an extension needs is in the core: the camera it is handed can be plain `glam` f64 values, as `tuile-overlay`'s are; the ground it stands on is #747's `DrawnGround` trait, already in the leaf. |
| `wgpu`-free | yes, entirely, not only "where possible" | possible because the engine creates every GPU object and generates every binding declaration. #739 already does the second for its medium (`tuile_atmosphere::mist::wgsl_bindings(group, binding)`, in #739); this generalises it. The atmosphere's GPU half lives behind a `wgpu` feature of `tuile-atmosphere` because it creates its own tables; an extension may not, so it needs no `wgpu` at all. |
| statically linked, never dynamic | yes | `wasm32-unknown-unknown` has no dynamic linking and a phone's application store forbids loading native code. A film farm runs the host's own film binary, built with its extensions (section 5.3). |
| never a script | yes | a script would be a second language beside the scene language. Code that must travel with a scene is a 5b module, sandboxed and metered; code that a host links is an extension. |

The three findings that constrain it:

- **The parameter vocabulary lives in the wrong crate for it.** The
  language's value types for a brought part's parameters,
  `tuile_scene::brought::ParamType`, are in `tuile-scene`, which depends on
  `tuile-atmosphere` and through it on `tuile-core`. An extension must
  declare its parameters in that vocabulary (section 6.2) without taking the
  scene crate. So `ParamType` moves down into `tuile-extension`, and
  `tuile-scene` re-exports it from where it is today.
- **The budget has no registry yet.** `tuile_budget::Class` is a closed enum
  of five (`TerrainMesh`, `Tiles3dMesh`, `Drape`, `Overlay`, `Sea`); the
  registry of `budget-extensible-resource-classes.md` and lot S0b of
  `scene-document-plan.md` are not built. What exists for memory a consumer
  holds outside the budget's resources is a reservation:
  `Budget::reserve_frame` and `ClientMessage::ReserveFrame { bytes }`, which
  today carry the local tone's targets (`FrameTargets::local_tone_bytes`).
  The first version charges extensions through it (section 5.1).
- **The two renderers disagree today about where a pass over the picture
  goes**, and about depth. #739 composes its mist in the viewer into the
  float scene before the local tone, and in the film in `present.wgsl`
  after the highlight roll-off, in display-linear light. The viewer's depth
  is forward (1 is far) and multisampled; the film's is reverse (0 is
  infinity) and supersampled. A contract that hands an extension "the
  depth" would carry both disagreements into every host's shader. The
  contract fixes one slot and hands a distance in metres instead (section
  3.2), which the viewer gets from a target its scene pass writes rather
  than from its depth (section 4.6): the depth WebGL2 cannot bind is then
  not needed at all.

### 2.2 The crate and its edges

```
tuile-extension  → tuile-overlay, glam; naga only behind the optional `check` feature
tuile-scene      → tuile-extension   (manifests, ParamType re-exported)
tuile-wgpu       → tuile-extension   (the picture pass's executor, the frame inputs)
tuile-viewer     → tuile-extension   (registration, the per-frame driver)
tuile-film       → tuile-extension   (registration, the per-frame driver, readiness)
tuile-film-gpu   → tuile-extension   (the picture pass inside the resolve)
tuile-core, tuile-budget             do not know extensions exist
```

The core is untouched, so rule 1 of `CLAUDE.md` is not in play: an extension
is render-side and scene-side. The budget sees bytes through the existing
reservation message, never an extension. `tuile-extension` claims wasm and
joins the `wasm` job's list.

`check` takes `naga` at the version `tuile-wgpu` already uses for its WebGL2
test (`naga` 30.0.1, `wgsl-in` and `glsl-out`). A host turns it on in its
own tests, so a shader outside the profile fails the host's checks, not a
person's launch; the engine runs the same check at registration (section
4.4).

**Rejected: the contract in `tuile-core`.** It would make every extension
take the core, and the core would grow a notion of drawing it must not have.
**Rejected: the contract in `tuile-wgpu`, with `wgpu` types** (a host gets a
device and records its pass). That is a drawing callback, the thing section
12 removes; it would also not reach the film's compute resolve, whose
targets are storage textures in a compute pass, not render passes. **Rejected:
one crate per contribution kind.** Two kinds today, one manifest across
them; a split would make a host that contributes both take two contracts
that must agree on the same identifier and parameters.

### 2.3 The trait, sketched

```rust
// crates/tuile-extension (proposed). Abridged.

/// What a host registers: a factory, one instance per scene layer that uses it.
/// `Send` on native, not on wasm32 (as the async traits of the core).
pub trait Extension: 'static {
    /// What it is and what it contributes: data, read once at registration.
    fn manifest(&self) -> &Manifest;
    /// An instance for one layer: its constant parameters, and the bytes of
    /// the textures it declared. Refused with a sentence that names the cause.
    fn instance(&self, setup: &Setup<'_>) -> Result<Box<dyn Instance>, Refusal>;
}

/// One layer's worth of an extension.
pub trait Instance {
    /// Once a frame, for the cyclopean camera, before anything is drawn.
    /// What it draws is a function of `cx` alone (section 5.4).
    fn frame(&mut self, cx: &FrameContext<'_>, out: &mut FrameOut<'_>) -> Readiness;
}

pub struct Manifest {
    pub id: &'static str,                 // "example.mist": `owner.name`, lowercase
    pub version: Version,                 // semantic; a scene names the major
    pub prefix: &'static str,             // "mist": every WGSL item it declares starts `mist_`
    pub params: &'static [ParamDecl],     // the language's values (section 6.2)
    pub geometry: bool,                   // contributes geometry
    pub pass: Option<PassDecl>,           // contributes a picture pass
    pub scales: bool,                     // honours `FrameContext::quality` (section 5.2)
}

pub struct PassDecl {
    pub wgsl: &'static str,               // functions only (section 4)
    pub function: &'static str,           // the one the engine calls
    pub uniform: &'static [UniformField], // laid out by the engine
    pub textures: &'static [TextureDecl], // created by the engine
}

pub struct FrameContext<'a> {
    pub clock: Clock,                     // scene_s, scene_start_s, shown_s (f64); film frame index
    pub params: &'a Params,               // evaluated at this frame's scene time
    pub camera: &'a View,                 // eye (ECEF f64), rotation, projection, viewport
    pub eyes: Option<&'a [View; 2]>,      // a stereo pair, when the frame has one
    pub light: &'a Light,                 // to the sun and the Moon, and what they give, in scene units
    pub rows: &'a dyn Rows,               // rows of the sources the layer names (section 6.4)
    pub quality: f32,                     // 1 in a film; under 1 only on the `accept` ladder
}

pub struct FrameOut<'a> {
    pub geometry: GeometryOut<'a>,        // set a named set, or leave it as it was
    pub uniform: UniformWriter<'a>,       // typed writes; no raw bytes
}

pub enum Readiness { Ready, Waiting(&'static str) }
```

There is no wall clock anywhere in `FrameContext`, no ground query (the
engine places; section 3.1), no device, no budget handle and no way to
reach another instance.

### 2.4 Registration

- **The viewer.** `ViewerHost` gains one method with an empty default,
  `fn extensions(&self) -> Vec<Arc<dyn Extension>>`, asked once with the
  other answers, before the window exists. The registry is checked then
  (section 4.4) and a refusal is a sentence shown as `ViewerHost::connect`'s
  errors are. `FrameHost` is not the place: it is per-frame and not `Send`
  on the web, and an extension is a capability of the build, not of a frame.
- **The film.** The film's render takes a registry beside its `Overlays`.
  The film binary a farm runs is the host's, so it is built with the same
  extensions as the host's viewer.
- **The web package.** `packages/tuile-viewer` is built by the engine with no
  extension. A host that wants its extensions in a page builds its own wasm
  of the viewer with them linked: there is no other way into a wasm module.

**Rejected: registering through `HostFrame` or `Overlays` methods**, one per
thing (the pattern `HostFrame::sea`, `Overlays::sea`, `Overlays::light`
follow today, and #739's `HostFrame::mist` and #749's `Overlays::grounded`
extend). Each new host feature then edits two engine traits, and the engine
learns the feature's name. That is exactly what an extension avoids.

---

## 3. What an extension may contribute

A closed list. A new kind is an engine change, reviewed as one; a host
cannot add a kind.

### 3.1 Geometry in the world

An instance hands, by named set, `OverlayMesh`es (as `HostFrame::overlays`
takes them today) or `GroundedMesh`es (#747), and leaves a set as it was
when nothing changed. A set is kept until it is set again, as
`OverlayLayers` keeps a layer: an extension whose shapes change once a
minute does not rebuild them sixty times a second.

The engine does the rest, with the code it already has or is getting:

- `GroundedMesh`es go into the renderer's `Placer` (#747), the one placement
  the viewer (#748) and the film (#749) share. The extension never reads the
  ground: it states each vertex's `HeightReference` (`Ellipsoid`, `Ground`,
  `Anchor`, `Span`) and the engine places it on the surface it draws, again
  whenever that surface changes under it;
- every setting of `OverlayMesh` holds as written in `tuile-overlay`: depth
  (`OverlayDepth`), blend, eyes (`OverlayEyes`), shadows (`OverlayShadow`),
  the shared vertex (`gpu::OverlayVertex`) and light (`gpu::LIGHT_WGSL`);
- positions keep the overlay rule: an f64 origin, f32 offsets from it.

This is the same geometry contract a host uses today through
`HostFrame::overlays` and #748's `OverlayLayers::set_grounded`; an extension
is a second door to the same room, not a second room.

### 3.2 A pass over the picture

**What it is.** One WGSL function, named in the manifest, that the engine
calls once per output pixel and per eye:

```wgsl
// Either form; the second says, by its signature, that it reads the distance.
fn example_mist_over(coord: vec2u, ray: vec3f) -> vec4f
fn example_mist_over(coord: vec2u, ray: vec3f, distance: f32) -> vec4f
```

- `coord`: the output pixel;
- `ray`: the unit direction of that pixel's line of sight from the eye that
  draws, along ECEF axes, in that eye's render space (the eye at the
  origin);
- `distance`: metres along `ray` to the nearest surface the frame drew that
  writes depth (the ground, a tileset, an opaque overlay), or the constant
  `TUILE_FAR` where the line of sight meets none. In the viewer it is read
  from the **scene distance**, a target the scene's own pass writes beside
  its colour, on WebGPU and WebGL2 alike (section 4.6). In the film it is
  derived from the film's own depth (reverse, supersampled), at the pixel's
  centre sample, as #739's film path reads it. An extension never sees a
  depth value, nor which of the two the renderer used;
- the result: **premultiplied**, `rgb` the light the extension adds along
  the line of sight and `a` the share of what is behind that it hides
  (one minus its transmittance).

**Where in the frame.** One slot, the same in both renderers:

| order | the viewer (`tuile-wgpu`) | the film (`tuile-film-gpu`) |
|---|---|---|
| 1 | the scene's pass: ground with its aerial perspective, sea, sky, tilesets, and the overlay meshes tested against the ground (`OverlayDepth::Terrain`) | the visibility raster and the compute resolve of the ground, the sky in `present` |
| 2 | **picture passes**, in the order of their layers | **picture passes**, called in `present` at output resolution, after the supersample's box filter and the exposure, before the highlight roll-off |
| 3 | the overlay meshes over the air (`OverlayDepth::Always`, `OverlaysOnly`) | the host's overlays, as `present` lays them today |
| 4 | the local tone's grid and picture pass (`tuile_wgpu::tone`), then what is drawn over the picture | the roll-off and the output curve |

So a picture pass stands **in the air and under what is over it**: it veils
the ground, the sea, the sky, a tileset and a trail laid on the ground, and
never a head-up readout. That is the split #739 already makes in the viewer
(`WorldOverlayRenderer::render_terrain_only`, then `render_after_mist`, in
#739); it becomes the engine's, named for what it means rather than for the
mist.

**In which light.** The result is composed into the **scene-linear** picture,
before the local tone and the roll-off, in the same units the ground is
drawn in. The engine hands the extension the light the ground is lit by this
frame (`Light` in `FrameContext`, the values of `tuile_atmosphere::frame_light`
that the ground's shading reads), so a medium lit by "the sun's illuminance
times its own albedo" is as bright as the ground under the same sun, dims at
dusk with it and is lifted by the exposure with it. This moves the film's
composition: #739 puts it after the roll-off, in display-linear light, which
the viewer does not.

**Rejected: display-linear colour, as #739's `MistLayer::colour`.** Such a
colour ignores the exposure and the light: a mist stated white is white at
night, and the viewer (before the local tone) and the film (after the
roll-off) then show two different pictures of one frame, which the vision
calls a bug in a renderer.

**How it is composed.** By the engine, always the same way:
`scene = scene × (1 − a) + rgb`, after sanitising (section 4.5). In the
viewer that is a full-screen pass with a premultiplied blend into the scene
target; in the film it is arithmetic inside `present`. The extension
chooses neither the blend nor the order.

**What it may read**: its arguments, the engine's frame inputs
(`tuile_frame`, section 3.3), its own uniform and textures. **What it may
write**: its result, nothing else. It does not read the picture's colour in
the first version (section 8.3: it would need a copy of the frame, and
neither user needs it).

**Several passes** compose in the order of their layers. Each is its own
draw in the viewer; in the film all are called, in order, from one `present`
built for the set of passes in the scene.

### 3.3 Inputs every frame

Two halves, one on each side of the CPU/GPU line.

On the CPU, `FrameContext` (section 2.3), once a frame, for the **cyclopean**
camera, before the frame is drawn, in f64. It is what the film's `Overlays`
already receives (`OverlayCamera`: the frame's camera, its eyes when it has
two) and what the viewer's `FrameHost` already receives, reduced to what an
extension may know.

On the GPU, `tuile_frame`, a uniform the engine writes **per eye** and
declares ahead of every extension's WGSL:

| field | what |
|---|---|
| `up` | the ellipsoid's vertical at the eye, unit |
| `eye_height_m` | the eye's height above the ellipsoid |
| `to_sun`, `to_moon` | unit, as the air shows them (lifted by refraction) |
| `sun`, `moon`, `sky` | the illuminance each gives, in the frame's scene units |
| `shown_s` | seconds of picture since the first one, for small phases only |
| `frame` | the frame's index, for the engine's hash |
| `viewport` | the output size in pixels |
| `eye` | 0 for one eye or the left, 1 for the right |
| `quality` | as `FrameContext::quality` |

and three helpers:

- `tuile_ray(coord) -> vec3f`: what the engine passes as `ray`, for an
  extension that needs a neighbour's;
- `tuile_height(p) -> f32`: the height above the ellipsoid of a point `p` of
  the drawing eye's render space, worked out from the eye's height, `up` and
  the local radius of curvature without any large number: the second-order
  form `h_eye + p·up + (|p|² − (p·up)²) / 2R`, whose error stays under a few
  metres at 300 km and whose terms stay small in f32. A medium laid in
  heights above the ground's datum follows the curve of the Earth with it,
  where one laid in a tangent plane at an anchor drifts upward away from the
  anchor (section 7.1);
- `tuile_hash(coord, salt) -> f32`: a hash of the pixel, the frame's index
  and a salt, for jitter. A pass may use its own instead, provided it is a
  pure function of the pixel and the frame's index (section 5.4), as #739's
  `mist_jitter` is.

Anything large and time-dependent is computed in f64 on the CPU and handed
small: the mist's wind drift, which is metres since the scene began, is
worked out in `frame` and written as an offset, as #739 already does
(`LayerUniform::shape`).

### 3.4 Resources

- **The uniform** is declared field by field (`UniformField`: a name and a
  kind among `position`, `direction`, `scalar`, `vec4`, `colour`, `count`,
  and a record repeated up to a declared bound). The engine generates the
  WGSL struct, lays it out for the strictest backend (the uniform-buffer
  rules WebGL2 inherits), packs it per eye and uploads it. A `position` is
  written as a `DVec3` in ECEF and narrowed by the engine relative to the
  eye that draws (section 5.7). A cap of 4 KiB keeps it under WebGL2's
  guaranteed uniform block size with room for the engine's own.
- **Textures** are declared by dimension, size, format (a closed list every
  backend filters: `rgba8unorm`, `r8unorm`, `rgba16float`), mip levels and
  addressing. The engine creates them, uploads the bytes the instance gives
  at `Setup` once, binds them with a sampler, and releases them with the
  instance. At most four per pass, so that the engine keeps its own units
  inside WebGL2's sixteen. No texture is written on the GPU by an extension
  in the first version.

**Rejected: a `bytemuck::Pod` uniform the extension lays out itself**, as
#739's `MistUniform`. It is shorter to write and it lets f32 ECEF through
unseen: nothing stops a field holding a raw Earth-centred position, which
is the jitter rule 7 of `CLAUDE.md` forbids. The typed declaration costs a
table in the manifest and buys three things: the rule held by type, the
layout right on WebGL2 by construction, and the WGSL struct never restated
by hand.

### 3.5 What is not offered

| not offered | why |
|---|---|
| replacing or editing the ground's shader, its lighting or its shadows | the ground is the engine's, and black ground is a bug: nothing a host writes may run where a hole can come from |
| touching tile selection, the traversal, the budget's decisions, the geometry server | the engine decides what is loaded; section 12 of the scene design |
| recording GPU commands, creating buffers, textures, pipelines, bind groups | every byte must be the engine's to charge, and every pass the engine's to order |
| a compute stage, storage buffers or textures, atomics, workgroup memory | none reaches WebGL2, and a compute stage would need its own pass in the viewer |
| writing depth, discarding fragments, reading the multisampled depth | the distance is handed; depth stays the engine's |
| reading back the picture, or the scene's colour (first version) | a readback stalls; reading the colour needs a copy (section 8.3) |
| a pass after the local tone (grading, a filter on the display's picture) | the look is the scene's `look`, not a host's |
| camera- or screen-space contributions | a readout, a title, a picture on the screen are layer kinds of the language (section 8 of the design) |
| replacing the air, the sky, a body, the medium | the design's 5b interfaces (`air`, `body`, `backdrop`, `medium`), traced |
| input events | the host keeps its input (`FrameHost::window_event`); an extension reads only its parameters |
| the network, files, a clock, randomness at play time | determinism (section 5.4) |

---

## 4. Shaders

### 4.1 One source everywhere

An extension's WGSL meets five consumers: the viewer on native WebGPU, in a
browser on WebGPU, in a browser on WebGL2 (wgpu's GL backend, translated by
naga to GLSL ES 3.00), the film natively and the film in wasm. The viewer
calls it from a fragment stage; the film calls it from the compute stage of
`present` (`tuile-film-gpu` draws one visibility raster and resolves the
rest in compute). So the extension writes **functions and constants only**,
and the engine writes the entry points.

### 4.2 The profile

| allowed | not allowed |
|---|---|
| functions, `const`, structs of its own | `@vertex`, `@fragment`, `@compute`, any entry point |
| f32, i32, u32, bool, vectors, matrices, arrays with a constant size | f16, f64 |
| loops (their cost is measured, section 5.2) | `@group`, `@binding`, any global variable of its own |
| `textureSampleLevel`, `textureLoad` on its declared textures | `textureSample` and any sampling with an implicit level (no derivatives in compute) |
| the engine's `tuile_frame`, `tuile_ray`, `tuile_hash`, `TUILE_FAR` | `dpdx`, `dpdy`, `fwidth` (no derivatives in compute) |
| its own uniform and textures, under its own names | `discard`, `var<storage>`, `var<workgroup>`, atomics, barriers |
| | `@builtin` of any kind: the engine passes what a stage would give |

Every item an extension declares is named with the prefix its manifest
declares (`mist_…` for a manifest that declares `mist`), which the registry
holds unique among the extensions it has; the engine's are `tuile_…` and
`TUILE_…`. In the film the functions of every pass and the engine's resolve
share one module, so names are what keeps them apart.

These are the limits `crates/tuile-wgpu/src/webgl2.rs` already holds the
viewer's own shaders to, plus the two that the compute resolve adds (no
derivatives, no implicit level), plus the one that keeps allocation the
engine's (no bindings).

### 4.3 What the engine puts around it

For each backend the engine assembles one module: its prelude (`tuile_frame`
and the helpers), the declarations it generates for the extension (its
uniform struct and binding, its textures and samplers at the group the
renderer chose, which is #739's `wgsl_bindings(group, binding)` made
general), the extension's source, and the wrapper: a full-screen triangle
and a fragment entry in the viewer, a call inside `present` in the film.

### 4.4 Checked at registration

When a registry is built (the viewer at start, the film before its first
frame), every pass is assembled for every form the host can take and checked
with naga, as `webgl2.rs` checks the engine's shaders today:

1. parsed (`naga::front::wgsl`) and validated with no optional capability;
2. walked: no entry point, no global but the generated ones, none of the
   forbidden expressions of 4.2, every name prefixed, the named function
   present with one of the two signatures;
3. on a host that may draw on WebGL2, written out as GLSL ES 3.00 for the
   fragment wrapper (`naga::back::glsl`, `Version::Embedded { version: 300,
   is_webgl: true }`);
4. its uniform and texture declarations checked against the caps of 3.4.

A failure is a refusal naming the extension, the item and the rule ("pass
`example.mist`: `textureSample` at line 41 samples with an implicit level,
which the film's compute resolve has no derivatives for; use
`textureSampleLevel`"). The same check is `tuile_extension::check` behind the
`check` feature, for the host's own tests: the engine's refusal at start is
the last line, not the first.

**Rejected: leaving validation to the device** (`create_shader_module`).
wgpu reports shader errors late, asynchronously, and per backend; a shader
that compiles on the developer's desktop and fails in someone's WebGL2
browser would be found by that person. **Rejected: checking at build time
only**, in a build script. It runs in the host's build, which the engine
does not control; the engine checks again because it is the engine that
promises the picture.

### 4.5 A backend that cannot run it, and the rule that generalises "black ground"

**WebGL2 is part of the promise.** "One source runs on WebGPU, on WebGL2
and in the film" is what the contract promises, and a picture pass that
reads the distance runs on WebGL2: the mist draws there. A pass written
under the profile of 4.2 is fragment arithmetic and texture reads, which
WebGL2 runs; the engine owes it the inputs it reads on WebGL2 too. #739
draws no mist on WebGL2 because it reads the frame's multisampled depth,
which WebGL2 cannot bind; that is a limit of how #739 got its distance, not
of the mist, and section 4.6 removes it, on every WebGL2 device, with or
without float colour targets.

**No backend the engine targets today is left out.** WebGPU (native and in
a page), WebGL2 (with and without `EXT_color_buffer_float`) and the film run
every contribution kind of the first version. The rule below remains for
what genuinely cannot: a backend added later before it is brought up to the
contract, and a device that fails at run time what its capabilities
promised (an allocation refused, the frame's reservation over the pool's
hard limit, section 5.1).

**The rule, generalising "black ground is a bug": an extension's absence is
never silent.** On a backend that cannot run a contribution, the scene that
needs it is refused, naming the extension and the reason, unless the scene
said the contribution may be given up (`accept: [full, off]` on its layer,
the design's ladder of section 13). Then the interactive host plays without
it and says so in `verdicts`, every frame it is off. A film never steps
down, so a film refuses. #739's behaviour on WebGL2 (the picture as without
mist, nothing said) is exactly what this forbids.

Two further cases complete the rule:

- **An extension cannot remove what the engine drew without its result
  saying so.** Its output is composed over, never written in place. A
  non-finite component makes that pixel's result zero (no contribution), `a`
  is clamped to `[0, 1]` and `rgb` to at least zero, and the frame's verdict
  counts the pixels sanitised, by extension. A full-opacity result is a
  look, and it is the author's; a NaN is a fault, and it is reported.
- **A contribution that was drawn stays drawn until it is replaced**
  (section 5.5).

### 4.6 The scene distance, on every backend, WebGL2 included

How a pass that reads `distance` gets it on WebGL2, what it costs, what it
asks of the profile, and how it is proved. It is its own lot (section 8.1,
E3), delivered before the mist is rebuilt on the contract, so the mist never
ships without WebGL2.

**What WebGL2 cannot do, and so what the design avoids.**

| WebGL2 limit | consequence |
|---|---|
| no multisampled texture can be sampled (GLSL ES 3.00 has no `sampler2DMS`) | the viewer's 4-sample depth (`SAMPLES` = 4) cannot be read by a later pass: #739's wall |
| wgpu offers no depth resolve (WebGPU has none in its API), and a depth blit is not something a wgpu pass can ask for | the depth cannot be resolved to one sample either |
| colour targets resolve by averaging their samples (a blit, on the GL backend) | whatever is written must decode correctly after an average |
| a float colour target is renderable, multisampled and blendable only with `EXT_color_buffer_float` (16-bit floats; 32-bit floats blend only with `EXT_float_blend`) | a float target where the device has the extension, and an 8-bit encoding where it has not |
| one blend state and one write mask for all the draw buffers of a draw (independent blending needs `OES_draw_buffers_indexed`) | a translucent draw cannot mask the distance target off; it must leave it unchanged through its own blend |
| sixteen texture units per fragment stage, which `webgl2.rs` holds the ground shader to (`WEBGL2_TEXTURE_UNITS`, filled by the ground's textures and its imagery slots) | the distance must not cost the ground a unit |

**Chosen: a distance target written by the scene's pass as a colour
attachment.** Rejected: a depth resolve. wgpu has none to offer, on WebGPU
or WebGL2; a resolve written by hand (a pass reading each depth sample)
needs the multisampled read WebGL2 lacks; and on WebGPU it would keep the
frame's depth stored, which a tile-based GPU otherwise never writes out.
A colour attachment uses what every backend has: render targets, a resolve
by average, and a blend.

**The target.** The scene's pass writes a second colour attachment beside
its colour, multisampled like it (4 samples) and resolved into a one-sample
texture at the end of the pass, exactly as the colour is. The multisampled
attachment is transient where the device allows it, as the local tone's
float target already is (`tuile_wgpu::tone`). Two encodings, chosen by the
device's capability, never by a setting:

| | float encoding | 8-bit encoding |
|---|---|---|
| where | WebGPU everywhere; WebGL2 with `EXT_color_buffer_float` (the condition the local tone already has) | WebGL2 without it |
| format | `R16Float` | `Rgba8Unorm` (two channels used), multisampled and blendable on every WebGL2 device |
| value | `w = 1024 / d`, `d` in metres; 0 for the sky | `w = d₀ / (d + d₀)` with `d₀` = 1 km, in 16-bit fixed point split over two channels: `hi = floor(w·255)/255`, `lo = fract(w·255)`; 0 for the sky |
| decoded | `d = 1024 / w` | `w = hi + lo / 255`, then `d = d₀ (1 − w) / w` |
| precision inside a surface | about 0.1 % of the distance, from metres to thousands of kilometres | under 0.1 % from 10 m to 100 km, under 1 % at 1,000 km |
| at an edge (a pixel's samples on two surfaces) | the average of reciprocals: a pixel half on a ridge 5 km away and half on the sky reads 10 km | the decode is linear in the two channels, so the average of the samples decodes to the average of their `w`, as the float target does; each channel is then rounded to 8 bits, which adds at most half a step of `hi` (1/510 in `w`, about 1.4 % of the distance at 5 km) on edge pixels only |

Both values are of the reciprocal kind (near is large, the sky is 0), so an
average at an edge errs on the near side, one pixel wide, and never marches
an edge pixel out to the far limit as an average of distances would.

**How every draw of the scene's pass meets it.** Every pipeline of the
scene's pass declares the second target. The ground, the sea, tilesets and
opaque overlays write their value with no blend; the sky writes 0; a
translucent draw (a translucent overlay, a blended layer) writes
`vec4f(0.0)`, which its own premultiplied blend (`One`, `OneMinusSrcAlpha`)
or additive blend (`One`, `One`) leaves unchanged. One blend state serves
both buffers, as WebGL2 requires, and the same rule holds on WebGPU, so
there is one code path. WebGL2 guarantees four draw buffers; two are used.

**Units and samplers.** The target is an attachment of the ground's pass,
not a texture it reads: the ground's sixteen units are untouched. The
picture pass binds the resolved target as one texture, read with
`textureLoad` (no sampler), and each of the extension's at most four
textures with exactly one sampler the engine pairs with it, since the GL
backend turns each texture-sampler pair into one unit: five units of
sixteen, and two uniform blocks (`tuile_frame` and the extension's) of the
twelve a fragment stage is guaranteed.

**On a device without a float scene.** Without `EXT_color_buffer_float` the
frame is drawn on `TonePath::Global`: one pass, the exposure and the
highlight roll-off applied in the scene's own shaders, no local tone. There
the engine's wrapper passes the extension's `rgb` through the same exposure
and roll-off the scene's shaders apply before composing it, so a veil is as
bright against the ground as on the local tone's path. The composition then
follows the roll-off instead of preceding it; on a veil's low light the
difference is small, and it is measured (below) rather than assumed.

**Only while read, and charged.** The target exists only while an active
pass reads `distance`. The scene's pipelines then take their two-target
variant, built when the first such pass becomes active, and drop back when
the last goes, with the target. A host frame (`HostPass`, a game engine's
targets) gets the attachment as tuile's own, beside the host's colour, as
the companion depth is today. Its bytes go to the frame's reservation
(section 5.1), at 1920×1080 (2,073,600 pixels):

| | 4-sample attachment | resolved | resident, tile-based GPU | resident, desktop GPU and WebGL2 |
|---|---|---|---|---|
| `R16Float` | 16.6 MB | 4.1 MB | **4.1 MB** (the attachment is transient) | **20.7 MB** |
| `Rgba8Unorm` | 33.2 MB | 8.3 MB | — (WebGL2 only) | **41.5 MB** |
| #739's kept depth, for comparison | | | 33 MB, and the frame's depth no longer transient | 33 MB |

The 8-bit encoding is the dearest, and only on the devices that have no
float target: it is the price of "the mist draws there". The time cost is
one more colour write per sample in the scene's pass and one resolve, both
proportional to the picture, measured by the instruments of section 5.2 on
each backend before the lot is marked ready.

The film is not concerned: it runs on WebGPU only (its resolve is compute)
and derives the distance from the depth it already keeps.

**What it asks of the profile (section 4.2), so one source runs
everywhere.** Already in the profile: no multisampled read, no derivatives,
no storage. Added by WebGL2:

- `distance` is good to the precision above, not to the bit: a pass must
  not compare it for equality, nor depend on it finer than 0.1 % inside a
  surface (1 % beyond 1,000 km) and a few per cent on an edge pixel;
- no reliance on infinities or NaN (GLSL ES 3.00 does not promise them;
  `TUILE_FAR` is a finite constant), and only 32-bit integers, which GLSL
  ES 3.00 has (#739's hash, all `u32` arithmetic and bit operations, runs);
- each declared texture sampled only through the sampler the engine pairs
  with it, so the unit count above holds;
- the extension's uniform within 4 KiB (section 3.4), laid out by the
  engine to the uniform-buffer rules WebGL2 inherits.

The registry checks all of them except the first, which is a rule on what a
pass may assume, held by the tests below.

**How it is proved: the same measured values on WebGL2 as on WebGPU.**

- **In the checks of every pull request**: the scene's shaders with their
  second output and the test pass, translated to GLSL ES 3.00 for WebGL
  (`webgl2.rs`, extended); the two encodings and their decodes as pure
  functions, tested on the CPU against the precision table above, edges
  included.
- **In the GPU tests** (`gpu-tests`, on every push to `main` and on demand
  for the lot's branch): the test slab drawn through the viewer's renderer
  on the backend the GPU tests already use (the WebGPU path), and on wgpu's GL
  backend under WebGL2's limits (`wgpu::Limits::downlevel_webgl2_defaults`)
  with each of the two encodings, the 8-bit one forced by a capability
  override. The measured transmittance of each within 0.02 of `e^(−σd)`; the
  float GL run within 0.01 of the WebGPU-path run; the 8-bit run within 0.015 of
  it (its precision), the Global path's within 0.03 (its composition after
  the roll-off). The viewer can already run on the GL backend
  (`tuile-viewer`'s `app/setup.rs` chooses it); the GL run needs a software
  GL driver in the CI image beside the software one it has, which is a deliberate change of
  the pinned image, as the conventions ask.
- **In a browser**: the web bench drives the same scene in a page on WebGL2
  and records the slab's transmittance, held to the same interval, before
  the lot is marked ready.

## 5. The contracts the engine keeps over extensions

### 5.1 The graphics budget

Every byte an extension uses is created by the engine, from a declaration
the engine sizes itself. The bytes charged are therefore the bytes created,
by construction, which is the conformance test of section 8b of the scene
design held without a test of the host's honesty.

| what | its bytes | charged, first version | charged, after lot S0b |
|---|---|---|---|
| its textures | from the declared size, format and mips | in the frame's reservation, while the instance is active | its own participant (`standing` lifetime) |
| its uniform | the laid-out size, one per eye in flight | the same | the same participant |
| its geometry's vertex and index buffers | `gpu::OverlayVertex` (48 bytes) × vertices, plus indices | the same | `Class::Overlay`, or its participant |
| the scene distance (viewer) | a 4-sample `R16Float` attachment (transient where the device allows), or `Rgba8Unorm` on WebGL2 without float targets, and its one-sample resolve, shared by every pass that reads it (section 4.6) | the same, once, only while at least one active pass reads it | the frame's participant |
| the film's depth kept for the distance | nothing new: the film's depth is stored rather than discarded on frames with a pass that reads it (as #739's film path does) | none: a batch budget | — |

**The frame's reservation** is the existing `Budget::reserve_frame`, carried
by `ClientMessage::ReserveFrame { bytes }`: today it is the local tone's
targets; with extensions it is their sum and the extensions' bytes,
recomputed when an instance becomes active or inactive or the surface
changes size. It is not a fixed reservation per class: it is exactly what
the active scene holds, and goes back to the pool when it is let go. The
budget's own law refuses a reservation over the pool's hard limit
(`ConfigError::FrameReserved`); the engine then does not activate the
instance, and that is a refusal or, with `accept` allowing it, a reported
step down. A batch budget (the film) is not short of room by design.

**The mist's depth copy disappears into the scene distance.** #739 keeps a
multisampled, non-transient depth (`FrameTargets::readable_depth`, about
33 MB at 1920×1080), made whenever any pass follows the frame (a head-up
overlay alone makes it), kept until the next resize, and charged nowhere;
its own description says so. Here the engine writes the scene distance of
section 4.6, only while a pass that reads it is active, charges it, and
drops it when none is: 4.1 MB resident at 1080p on a tile-based GPU, 20.7 MB
on a desktop GPU or on WebGL2 with float targets, 41.5 MB on WebGL2 without
them (the 8-bit encoding). The frame's own depth stays transient,
because nothing reads it after the pass.

The first version also charges the world overlays' buffers, which no host's
overlay is charged for today (`WorldOverlayRenderer` holds them outside the
budget): an extension's geometry must not be the first thing counted while
the same shapes handed through `HostFrame::overlays` are not.

### 5.2 The per-frame cost

Measured always, bounded where it can be:

- **measured**: the CPU time of each instance's `frame` call; the vertices
  its geometry placed (`Placement` of #747); the GPU time of each pass with
  timestamp queries where the device has them (`wgpu::Features::TIMESTAMP_QUERY`,
  as `tuile-wgpu`'s compression lane already uses), and marked "not
  measured" where it has none;
- **reported, by extension identifier**: in the viewer's session log (a
  `control::log::Observer` topic) and telemetry, in the film's `Observer`
  (`tuile-film-native`'s `FrameOut`), and in the budget's `FrameRecord`.
  These are the instruments that already exist; an extension adds lines to
  them, not an instrument of its own;
- **bounded, interactively**: an extension that declares `scales` honours
  `FrameContext::quality` in its own terms (steps along a line of sight,
  layers marched); the player moves that number continuously from the
  measured share of the frame the extension takes, never on a threshold.
  One that does not scale is whole or, if its layer's `accept` allows it,
  off. A GPU cannot pre-empt a pass, so there is no hard time limit;
- **never bounded in a film**: quality is 1, and the cost is reported.

The geometry's placement is bounded as #748 bounds it for every host:
`GROUNDED_VERTICES_PER_FRAME` (#748) interactively, none in a film.

### 5.3 The film's exactness

The film is the first case this contract is written for, not a port added
after the viewer: everything below is in the contract crate from its first
version (section 8.1, E1), and the first implementation lot proves it in
the film and the viewer together (E2).

A film is exact or the frame fails. Each instance returns a `Readiness`
from `frame`; on top of it the engine knows two things of its own: whether
the instance's textures are uploaded, and whether its geometry stands on the
ground as drawn (`Placement::is_exact`, #747, which #749 already makes a
condition of a film frame). The film fails a frame, with the extension's
sentence, when any of the three is not true. Interactively the instance's
last uniform and last placement are kept, and the verdict says it is
waiting.

The binary a farm runs must have the extensions a film's scene names, at a
compatible version: a render node that does not refuses the job before its
first frame, naming them. The film records, beside the scene's digest, each
extension's identifier, exact version and the digest of its manifest, so two
renders can be told apart when an extension changed under the same scene.
The record is a type of the contract crate (`FilmRecord`, proposed), written
by the film and read back by whoever compares two renders.

What an extension reads of a host's data is baked with the film (section
6.4): the rows of the `host` sources its layer names are part of the film's
inputs, so a chunk rendered on another machine, a week later, reads the
same rows.

### 5.4 Determinism

An extension's output for a frame must be a function of the scene's inputs
and that frame's time, the same on every machine:

- `FrameContext` carries no wall clock, no randomness and no device; the
  parameters it carries are evaluated by the engine at the frame's scene
  time, so a parameter that is a signal over time is the language's, not
  the extension's;
- an instance may keep state between calls only as a cache whose absence
  changes nothing drawn. The test: the film calls `frame` for frames out of
  order (a chunk that starts in the middle, and a shuffled order in a test),
  and the pictures equal those of the whole film within a stated bound (the
  chunk law of the scene design's section 12, held here for extensions);
- jitter is a pure function of the pixel and the frame's index
  (`tuile_hash`, or the extension's own such as #739's `mist_jitter`); there
  is no other noise source;
- "the same on every machine" is held as the engine holds its own shading:
  equal within measured bounds across backends, not bit for bit.

### 5.5 Swap, never gap

The engine does the swapping, so the extension cannot get it wrong:

- a new geometry set is placed and uploaded before the old one is released,
  and a mesh whose ground changed keeps its old placement until the new one
  is made (`Placer`, #747: "there is no instant without one");
- a new uniform takes effect on the next frame drawn; a texture replaced
  (a new size) is created and uploaded before the bind group switches, and
  the old one is released after the frame that last used it;
- a contribution once drawn is not withdrawn because its instance is
  `Waiting`: its last uniform and placement stay. It is withdrawn when the
  scene says so (`visible`, `opacity`, a patch removing the layer), which is
  the author's intent, not a gap.

### 5.6 Stereo

`frame` is called once per frame, for the cyclopean camera, as the film's
`Overlays::frame` is: a shape is one shape seen from two eyes. Geometry is
drawn in each eye as `OverlayEyes` says. A picture pass runs once per eye,
with that eye's `ray`, `distance` and `tuile_frame`, and with its uniform
packed for that eye (positions narrowed relative to that eye). An extension
cannot make the two eyes disagree except through `OverlayEyes` on a mesh.

### 5.7 f64 until rebasing

An extension never sees raw f32 ECEF:

- on the CPU it works in f64 (`FrameContext` is `glam` f64);
- its geometry carries an f64 origin and f32 offsets, as every overlay does;
- its uniform's positions are written as `DVec3` and narrowed by the engine,
  per eye, as offsets from that eye; directions are unit vectors, which f32
  carries;
- its shader works in the drawing eye's render space, where `ray` and every
  position it is given live.

---

## 6. The scene language

### 6.1 Declaring and using an extension

An extension is **declared in `define`**, like a 5b module, and **used as a
layer** of `kind: extension`, with the `use` and `with` of the design's
parts with parameters:

```yaml
scene: 0
define:
  veil:
    extension: { id: example.mist, version: "1" }    # the major version this scene was written for
layers:
  - name: aerial
    kind: imagery
    from: { tiles: { template: "https://tiles.example/{z}/{x}/{y}.webp", levels: [0, 19] } }
  - name: valley-mist
    kind: extension
    use: veil
    with:
      anchor: { lon: 6.86, lat: 45.92, height_m: 1000 }
      layers:                    # #739's layer parameters, with their names
        - base_m: 1000           # metres above the ellipsoid
          top_m: 1400
          coverage: { keys: [[0, 0.6], [900, 0.15]] }    # the mist lifts over fifteen minutes
          extinction: 0.004
          scale_m: 2500
          warp: 0.3
          wind_m_s: [2, 0.5]     # east, north
          colour: "#eef2f8"      # a reflectance, lit by the frame's sun and sky"
    accept: [full, off]          # a host that cannot run it may play without it, and says so
```

- **Why a layer.** "Everything drawn is a layer" (section 8 of the design):
  one way to show, hide, fade, order, pick and step down. An extension's
  layer takes the common properties that mean something for it: `visible`,
  `opacity` (it scales a picture pass's result, and a mesh's alpha), `accept`,
  `from` (section 6.4). The order of layers orders picture passes among
  themselves; it does not move a pass out of its slot (section 3.2).
- **Why `define`.** That is where the design declares everything that is
  named and reused, modules included (`define: my-rig: { module: { … } }`);
  two layers may use one declaration with different arguments, and a library
  (a document with only `define`) may carry the declaration, so a scene that
  imports a library of looks inherits its needs.
- **`needs` is derived.** The design's `needs` lists capabilities a host must
  have; for extensions the model derives `extension/example.mist@1` from the
  declarations, so an author cannot forget one. (The model refuses `needs`,
  `define` and `import` today as not read in this version; the extension
  entry of `define` is the first piece of `define` it would read.)
- **Versions.** A scene names an identifier and a major version; a host
  plays it with any registered version of that major whose minor is at least
  the one written, if one is written (`"1.2"`). The scene's digest covers
  the declaration; the film records the exact build (section 5.3).

**Rejected: a top-level `extensions:` part.** Simpler to read in one place,
but it is a ninth part for something `define` already does, and it cannot be
carried by an imported library. This choice is the owner's (D3).
**Rejected: kinds under a namespace (`kind: ext.example.mist.veil`).** It
opens the set of kinds in the schema, which rule 5 of the design keeps
closed, and it restates `use`/`with` in a string.
**Rejected: the mist under `atmosphere`** (#739 proposed `atmosphere.mist`).
The `atmosphere` part is the engine's model, read against the calibration's
schema, and what is in it lights the ground and fades the distance. A host's
medium composed over the picture does neither; placing it there would say it
does.

### 6.2 Parameters: declared in the language's values

An extension declares its parameters as data, in the vocabulary the
language already uses for a module's parameters (`ParamType`: number,
angle, point, pose, colour, text, bool), widened by three things the two
users need:

- a **range** for a number (`coverage` in `[0, 1]`), and a default;
- a **domain**: `constant`, or `scene time` (the parameter may be any
  expression of scene time the language allows a layer in the world);
- a **list of records** with a bound (`layers`: at most 4 records of the
  fields above), whose length is a constant and whose fields are each a
  parameter; and a **fixed-length list of numbers** (`wind_m_s`: east and
  north), each a parameter.

```rust
// The mist's manifest, abridged (proposed types): #739's `MistLayer`
// fields, with their names and its `Default` as the defaults.
const LAYER: &[ParamDecl] = &[
    ParamDecl::number("base_m").default(1_000.0), ParamDecl::number("top_m").default(1_600.0),
    ParamDecl::number("coverage").range(0.0, 1.0).default(0.35).over_time(),
    ParamDecl::number("extinction").at_least(0.0).default(0.0025).over_time(),
    ParamDecl::number("scale_m").above(0.0).default(3_000.0),
    ParamDecl::number("warp").at_least(0.0).default(0.3),
    ParamDecl::numbers("wind_m_s", 2).default(&[0.0, 0.0]).over_time(),
    ParamDecl::colour("colour"),
];
const PARAMS: &[ParamDecl] = &[
    ParamDecl::point("anchor"),
    ParamDecl::list("layers", LAYER).at_most(4),
];
```

Because they are the language's values, three things follow without a line
of extension code: a parameter can be `{ keys: … }`, `{ ref: … }` or any
expression its domain allows; the model evaluates it each frame at scene
time and hands the instance numbers (`FrameContext::params`); and a refusal
names the node the way every refusal does ("layers/1/with/layers/0/coverage:
1.4 is outside [0, 1]").

**Rejected: a JSON Schema fragment the extension writes** (with `schemars`,
say). It lets an extension invent shapes the language does not have (a
`null`, an unbounded list, a time written its own way), it breaks rule 3 of
the design (one vocabulary of expressions for everything that varies), and
the generated surfaces could not type it.

### 6.3 How a host's schema joins the validator and the packages

The manifest is data, so it travels as data:

- `Manifest` serialises to JSON (its identifier, version, parameters,
  contributions). A host's build writes it beside its binary; its digest is
  what the film records;
- the model validates a document against a set of manifests
  (`validate_with(document, manifests)`, proposed), and emits the schema with
  them merged (`json_schema_with(manifests)`, proposed, beside today's
  `tuile_scene::schema::json_schema`): an editor then completes `with:` for
  `use: veil`;
- the Python and TypeScript packages are the Rust model compiled
  (`tuile-scene-python`, `tuile-scene-web`), so they take manifests as JSON
  at run time and validate with them, with no rebuild. Their generated types
  (`tuile_scene::types`) type an extension layer generically (`use`, `with`
  as a record of the language's expressions); a host that wants typed
  builders for its own parameters runs the same generator over its manifest.

Validation has two levels, and the difference matters to authoring tools:
**well formed** (the engine's part of the document, and each extension
declaration written as one) needs no manifest; **playable here** (the
extension known, at a compatible version, its arguments valid) needs the
host's. An editor without the host's manifests can still check the rest.

### 6.4 Where an extension's data comes from

What an extension draws is a function of its parameters, the rows of the
sources its layer names, scene time and the view. It reads no file and no
network at play time. A host's data reaches it as a `host` source, the
design's door for "bytes, features or rows the host provides; data, never
drawing" (section 6 of the design), named in the layer's `from` and given to
the instance as `FrameContext::rows`.

- **In a film, first.** The bake reads the host source's rows once and
  stores them with the film's other inputs, under their digest. Every frame,
  on every machine of a farm, the instance is handed those stored rows
  through the same `Rows` it would read live. The picture is a function of
  what was baked, and the film's record names the rows' digest beside the
  extension's (section 5.3).
- **Interactively, the same sources read live.** The viewer hands the
  instance the rows the host provides now, through the same `Rows`; a
  source that grows (the design's streams, section 6 of the design) is read
  as it grows, and `Rows::version` tells the instance when to rebuild. The
  instance's code does not know which of the two it is reading.

### 6.5 Against the design's `define`, `import`, modules and `beside`

| mechanism | what it is | how an extension meets it |
|---|---|---|
| `define` | named expressions, parts, sources, module declarations | declares an extension; its arguments may `ref` definitions |
| parts with parameters (`use`, `with`) | substitution at validation | the same words on an extension layer; an extension layer may sit inside a part (a library's "valley mist" preset) |
| `import` | another document's `define`, by address and digest | an imported library may declare extensions; their needs follow the import |
| modules (5b, road 3) | an author's sandboxed code named by digest | separate: a module travels with the scene and runs anywhere that runs modules; an extension is linked by a host. An extension that contributes only geometry answers the same question as a `layer` module. The picture pass is an extension's only |
| `beside` | a page's framework drawing at a place in the order | separate: browser only, the framework's own renderer; an extension runs inside the engine on every host |

### 6.6 A scene that names an extension the host does not have

Refused, before anything is fetched, naming it: "this scene uses extension
`example.mist` version 1, which this viewer does not have (it has:
`example.spans` 2)". `accept: [full, off]` does not cover it: `accept`
lets a host give up something it knows and cannot afford; it cannot vouch
for parameters it cannot even validate. A registered extension of another
major version is refused naming both versions.

---

## 7. The two users, written out

Both are written as a host would write them, in a host's crate. No engine
name in them refers to what they draw.

### 7.1 The mist as an extension, rebuilt from the contributor's code

The rebuild **reuses the contributor's code** of #739 (closed, its branch
`feat/volumetric-mist` kept, its commits also in #752): his density field,
his march, his layer parameters, his film path. It is adapted to the
contract, not rewritten. Below, piece by piece, with #739's names.

**Into the host's crate, unchanged** (moved, the prefix `mist_` kept: the
manifest declares `mist` as its prefix, section 4.2):

| #739 | what it is |
|---|---|
| `mist_hash`, `mist_gradient`, `mist_quintic`, `mist_noise`, `mist_fbm` (`tuile-atmosphere/src/mist.wgsl`) | the gradient noise from an integer hash and its four rotated octaves: no texture, the same bytes everywhere |
| `mist_density(q, l)` | a layer's density at a point: the warped noise cut above the coverage, thinned to the band's floor and ceiling |
| `mist_lit(q, l, lean)` | how a point is lit, brighter towards the band's top and the sun's side |
| `mist_jitter(pixel)` | the per-pixel offset of the samples: a pure function of the pixel, which section 5.4 allows |
| `MistLayer` and its fields: `base_m`, `top_m`, `coverage`, `extinction`, `scale_m`, `warp`, `wind_m_s`, `colour`; its `Default` | the layer parameters, which become the manifest's parameters with the same names (section 6.2) |
| `MOST_LAYERS` = 4 | the bound of the `layers` list |
| `MistField::frame` (east, north, up at the anchor) and `MistField::is_empty` | the noise's frame, and "nothing to draw" |
| the tests of `mist.rs`: the frame is orthonormal, an empty field, the wind drifts the patches | kept beside the code they test |

**Into the host's crate, adapted** (each change the contract asks for, and
no other):

| #739 | adapted to | why |
|---|---|---|
| `mist_march(origin, direction, farthest, jitter)`: band crossings against planes in the anchor's tangent frame | the same march, the crossings found by solving `tuile_height` along the ray (a quadratic in the distance with small coefficients; one interval or two, a grazing line leaving a shell and entering it again) | heights above the ellipsoid instead of the tangent plane: a band 400 m thick stays 400 m above the ground's datum 20 km from its anchor, where the tangent plane has risen 31 m |
| `mist_local(p)`: east, north, up metres from the anchor | east and north from the anchor (unchanged, for the noise), height from `tuile_height(p)` | the same |
| `base_m`, `top_m`: metres above the anchor | metres above the ellipsoid | the same |
| `colour`: display-linear, "as lit from above" | the same key, now a reflectance multiplied by `tuile_frame.sun` and `tuile_frame.sky` in `mist_march` | one slot before the local tone, in scene-linear light (section 3.2): the veil darkens at dusk with the ground |
| `MistUniform`, `LayerUniform`, `MistUniform::of`: a `Pod` struct packed from the render origin | the declared uniform with the same fields (the anchor as a position, east, north, up as directions, a record per layer with its band, shape and drift, the steps, the reach), written in `frame` | positions narrowed by the engine per eye (section 3.4) |
| `MistField::time`, set by the host; the drift `wind × time` packed in `LayerUniform::shape` | the same drift, worked out in f64 from `FrameContext::clock` | the scene's clock, the same in a film and live |
| `STEPS` = 40 (viewer) and `MIST_STEPS` = 56 (film) | one number at quality 1 in both, scaled by `quality` interactively | two modes, one picture |
| the end of `fs_mist` (viewer) and of `mist_here` (film): ray from `inverse_view_proj`, `farthest` from the depth, then `mist_march` | `fn mist_over(coord, ray, distance) -> vec4f`, calling `mist_march` with the engine's `ray` and `distance` | distance instead of depth: the engine now computes both |

**What the engine now does in their place** (generic, in E2, each piece
generalised from his code where his code had it):

| #739 | becomes, in the engine |
|---|---|
| `wgsl_bindings(group, binding)` | the declarations the engine generates for every extension (section 4.3) |
| `MistRenderer`, `vs_mist`, `fs_mist`'s ray and depth reading (`tuile-wgpu/src/mist.rs`, `mist.wgsl`) | the viewer's pass executor: a full-screen triangle, the ray from the frame's inverse view-projection, the distance from the scene distance target |
| `FrameTargets::readable_depth`, `FramePass::depth` | the scene distance target (section 4.6), charged, made only while read |
| `WorldOverlayRenderer::render_terrain_only`, `render_after_mist` | the overlays split around every picture pass, "in the air" and "over the air" |
| the film path: `mist_here` in `present.wgsl` (ray from the inverse view-projection, the film's depth at the pixel's centre sample), the depth stored on frames with mist, `inverse_in_f64`, `FilmGpu::set_mist` and its uniform and bind group, `gpu.set_mist(overlays.mist(frame))` in `tuile-film-native` | the film's pass support for every extension, kept as written except for the place it composes (before the roll-off, not after it with a clamp) |
| `tests/frame_attachments.rs` (a pass after the frame reads what the frame wrote, twice on the same targets) | the scene distance target's test |
| `HostFrame::mist`, `Overlays::mist` | gone: the mist is a scene layer, and the host registers the extension |
| drawn nowhere on WebGL2, silently | drawn on every WebGL2 device, through the scene distance in its float or 8-bit encoding (section 4.6), proved by the same interval as on WebGPU |

**Authorship.** The host crate's first commit is the contributor's files
moved unchanged, committed with his authorship (author and date of the
origin commit, `fb4ed711` in #752), its message naming that commit. The
adaptations follow as separate commits, so what is his and what was changed
can be read in the history. In the engine, each commit that generalises a
piece of his code (the film path, the overlay split, the depth test) names
the origin commit in its message.

The instance, abridged:

```rust
impl Instance for Mist {
    fn frame(&mut self, cx: &FrameContext<'_>, out: &mut FrameOut<'_>) -> Readiness {
        let field = field_of(cx.params);                        // MistField, rebuilt from the parameters
        let [east, north, up] = field.frame();                  // #739's, unchanged
        out.uniform.position("anchor", field.anchor);          // narrowed by the engine, per eye
        out.uniform.direction("east", east);
        out.uniform.direction("north", north);
        out.uniform.direction("up", up);
        let since = cx.clock.scene_s - cx.clock.scene_start_s;  // f64
        for (i, layer) in field.layers.iter().take(MOST_LAYERS).enumerate() {
            out.uniform.record("layers", i)
                .vec4("band", [layer.base_m as f32, layer.top_m as f32,
                               layer.coverage as f32, layer.extinction as f32])
                .vec4("shape", shape(layer, since))             // scale, warp, drift east and north: #739's
                .colour("colour", layer.colour);
        }
        out.uniform.count("count", field.layers.len().min(MOST_LAYERS) as u32);
        out.uniform.scalar("steps", (MARCH_STEPS as f32 * cx.quality).max(6.0));
        Readiness::Ready
    }
}
```

```wgsl
// The engine has declared `mist` (the uniform) and `tuile_frame` above
// #739's medium, which follows unchanged but for `mist_local` and the
// crossings in `mist_march`.
fn mist_over(coord: vec2u, ray: vec3f, distance: f32) -> vec4f {
    if (mist.count == 0u) {
        return vec4f(0.0);
    }
    let farthest = min(distance, mist.reach.x);
    return mist_march(vec3f(0.0), ray, farthest, mist_jitter(vec2f(coord)));
}
```

### 7.2 Objects on the relief as an extension

A host crate (call it `spans`) turns rows of supports and spans into
`GroundedMesh`es. It never reads the ground.

- A **support** (a column, a station) is a mesh whose vertices are all
  `HeightReference::Anchor(n)`, `n` its foot: the engine moves it rigidly
  along that anchor's vertical, so it stands level on the drawn ground, its
  top flat. With normals it is lit (`gpu::LIGHT_WGSL`).
- A **line** hung between two supports is a ribbon whose ends are
  `HeightReference::Anchor` at the top of each support and whose interior is
  `HeightReference::Span { from, to, at }`, each vertex stated as far below
  the span as it sags: the ends follow the ground, the interior follows the
  ends, the sag stays what was stated (#747's module documentation).
- Widths are in metres, so the meshes do not depend on the camera and are
  set once; they are set again only when the rows or the parameters change.
  A width in pixels would make the extension rebuild its meshes every frame
  from `FrameContext::camera`, which it may, at the cost the engine
  measures.

```yaml
define:
  spans:   { extension: { id: example.spans, version: "2" } }
  network: { source: { gives: features, from: { host: { name: network } },
                       columns: [id, kind, lon, lat, top_m, to, sag_m] } }
layers:
  - name: lines
    kind: extension
    use: spans
    from: { ref: network }
    with:
      line_width_m: 0.4
      line_colour: "#2b2b2b"
      support_colour: "#8a8f96"
```

```rust
impl Instance for Spans {
    fn frame(&mut self, cx: &FrameContext<'_>, out: &mut FrameOut<'_>) -> Readiness {
        if cx.rows.version() != self.built_from || cx.params.changed() {
            let meshes: Vec<GroundedMesh> = build(cx.rows, cx.params);  // anchors, spans, sags
            out.geometry.set("network", meshes);                       // placed by the engine
            self.built_from = cx.rows.version();
        }
        Readiness::Ready      // whether they stand on the ground is the engine's (`Placement`)
    }
}
```

In the film a frame on which a shape cannot stand on the ground as drawn
fails, as #749 already does for the host's own grounded layers; in the
viewer the shape keeps its last placement, or waits unplaced, and the
verdict counts it (`Placement`'s `behind` and `waiting`).

---

## 8. Delivery

### 8.1 The pull requests, in order

The film is designed in from the base: the contract crate carries the
film's side from its first version, and the first implementation lot proves
one test extension in **both** renderers, from one WGSL source, with the
same measured values. There is no viewer-only lot.

| | pull request | needs | what it proves |
|---|---|---|---|
| E0 | this document, and the amendment of sections 5b and 12 of the scene design | — | — |
| E1 | `tuile-extension`, the whole contract, the film's side included: `Extension`, `Instance`, `Manifest`, its JSON form and its digest; `ParamDecl` (with `ParamType` moved from `tuile-scene` and re-exported there); `UniformField`, the layout and the per-eye narrowing; `TextureDecl` and its bytes; `FrameContext` and its `Clock` (scene and shown seconds, the film's frame index, no wall clock); `Readiness`, with the rule that a film fails a frame on `Waiting`; `Rows`, read live or from a baked set under its digest; `FilmRecord` (each extension's identifier, version, manifest digest and the digest of the rows it read); `check` behind its feature. Claimed by the `wasm` job | — | the profile's refusals, the layout, the bytes, the narrowing, a manifest's digest stable across its two notations, baked rows read back to the same digest |
| E2 | **the picture pass in both renderers**, with the test extension: in `tuile-wgpu` the pass executor, the scene distance target in its float encoding (section 4.6), `tuile_frame`, sanitising, timestamps, the overlays split around the passes; in `tuile-film-gpu` the passes inside `present` before the roll-off and the distance from the film's depth; the registry and the per-frame driver in `tuile-viewer` (`ViewerHost::extensions`) and in `tuile-film` / `tuile-film-native`, readiness failing a film frame, the `FilmRecord` written; the frame's reservation summed; verdicts and observer lines | E1 | the same WGSL source drawn by the viewer and the film, with the same measured transmittance within a stated interval (section 8.4); the slot; the budget; exactness; determinism and the chunk law; stereo |
| E3 | **the picture pass on WebGL2**: the scene distance on the GL backend in both encodings (float with `EXT_color_buffer_float`, 8-bit without), the composition on `TonePath::Global`, the profile's WebGL2 rules in the registry, the GL backend run in the GPU tests and the CI image's software GL driver | E2 | the test slab on WebGL2 within the intervals of section 4.6 of the WebGPU run, in each encoding, natively on the GL backend and in a browser on the web bench |
| E4 | **geometry in both renderers**: an instance's `GroundedMesh`es into the viewer's grounded layers (#748) and the film's (#749), through the same `Placer`; their buffers charged | E2, #747, #748, #749 | the test column standing on the drawn ground in both, its foot height equal within a stated bound; a film frame on which it cannot stand fails |
| E5 | the scene language: the `extension` entry of `define`, `kind: extension` layers with `use`, `with`, `from`, `accept`; `validate_with`, `json_schema_with`; the packages validating with manifests; the derived needs; the refusal of an unknown extension; a `host` source's rows baked with a film and read live in the viewer, through the same `Rows` | E1 | refusals by node, signals over time evaluated per frame, digest coverage, the film reading its baked rows when the live ones have changed |
| E6 | outside Tuile: the mist rebuilt in the host's crate from #739's code (section 7.1), with its authorship, drawing in the host's viewer on WebGPU and WebGL2 and in its film; the objects on the relief as another extension | E2, E3, E4, E5 | the two users, on the host's side; the mist ships only once E3 has landed |

E2 is the largest. If its diff passes the conventions' size, it is stacked
by layer, never by renderer. E3 is the WebGL2 backend of the viewer (the
film has no WebGL2 to serve), and comes before the mist is rebuilt, so the
mist never ships without it.

The **test extension** lives in the workspace and draws nothing a host would
ship: a slab of constant extinction between two heights above the ellipsoid
(so its transmittance has a closed form) and a column on an anchor (so its
placement has one). It is what E2 to E5 test against; the real mist
never enters the repository.

### 8.2 What the drafts become

- **#739** is closed, not merged; its branch `feat/volumetric-mist` is kept
  and its commits are also in #752. Its generic pieces are redone in E2
  under the contract, each generalised from the contributor's code where it
  had them (the film path, the overlay split, the depth test become the
  distance target's); its medium moves to the host's crate in E6 by a commit
  that keeps his authorship (section 7.1). Its own description already
  lists what the redo fixes: the kept depth made with a head-up overlay
  alone, kept until a resize and charged nowhere, and nothing drawn on
  WebGL2 without a word.
- **#747** is the geometry contribution's substrate and stays as it is.
- **#748** and **#749** stay as they are and merge as the host's door to
  grounded shapes (`OverlayLayers::set_grounded`, `Overlays::grounded`); E4
  feeds an extension's geometry into the same `Placer`. Both host doors
  close together when the scene design's lot S14 removes the film's overlay
  trait and the host overlay surfaces; from then an extension (or a layer
  kind of the language) is the only way shapes enter.

### 8.3 Not in the first version

- reading the scene's colour in a pass (needs a frame-sized copy, charged;
  no user needs it yet);
- a pass at a reduced resolution with an upsampling;
- textures written on the GPU by an extension, compute stages;
- picking on an extension's geometry, and the `anchors` report for it;
- an extension's medium casting shadows on the ground or taking the
  ground's;
- camera- and screen-space contributions;
- 5b modules implementing any contribution;
- an extension's own participant in the budget (after lot S0b).

### 8.4 The tests that prove each contract

Interval tests on measured quantities, never a frozen picture.

| contract | test |
|---|---|
| profile | each forbidden item of 4.2 refused with its rule, by `check` and by the registry; a duplicate prefix refused; a texture sampled with a second sampler refused; the test pass translated to GLSL ES 3.00 for the WebGL2 profile |
| WebGL2 | the test slab on the GL backend under WebGL2's limits, float and 8-bit encodings and the Global path, and in a browser: within the intervals of section 4.6 of the WebGPU run |
| two renderers, one picture | the test slab of extinction σ between two heights, seen straight down over flat ground, drawn by the viewer and by the film from the same WGSL: the measured transmittance of each within 0.02 of `e^(−σd)` and the two within 0.01 of each other. The bounds: the march's step error at quality 1, the 8-bit output (1/255), the 16-bit distance (0.1 %) |
| composition and slot | over ground of measured radiance L, the pixel within an interval of `L·T + S`; an `OverlayDepth::Terrain` trail behind the slab attenuated by the same factor; an `OverlayDepth::Always` readout unchanged within a small bound |
| light | the slab under two sun elevations: its added light changes in the same ratio as the ground's, within a bound |
| scene distance | the two encodings and their decodes against the precision table of section 4.6, on the CPU; on flat ground at a known distance, the distance read within that precision in each encoding; at a ridge-sky edge, within [d, 2d]; under a translucent overlay, the ground's distance unchanged; the target and its bytes absent from the frame's reservation while no active pass reads it, present while one does |
| budget | bytes in the frame's reservation equal the sum of the bytes created, with the slab active, inactive, and after a resize |
| cost | each extension's line present in the observer records; GPU time where timestamps exist, "not measured" where not |
| readiness | an extension `Waiting` on frame 3 fails frame 3 of a film, with its sentence; interactively its last uniform stays drawn |
| determinism | a film rendered whole and in two chunks, and with `frame` called out of order: the pictures equal within a stated bound |
| baked data | a film baked from a host source, rendered after the live rows changed: its pictures and its `FilmRecord` unchanged |
| sanitising | a pass returning NaN on half the picture: that half equals the picture without it, and the verdict counts the pixels |
| swap | a texture resized while drawn: no frame drawn without it; a geometry set replaced: no frame without a placement (as #747's tests) |
| stereo | the slab in a stereo frame: each eye's pass reads its own eye's distance; the mono frame equals the cyclopean |
| f64 | the slab anchored at an ECEF position of 6.4·10⁶ m: every position packed in the uniform is under a bound relative to the eye; `tuile_height` within a few metres of the f64 height 300 km out |
| scene | an unknown extension refused naming it; an argument out of range refused at its node; a `keys` parameter evaluated at two scene times gives the two values; two documents differing only in the declaration have two digests |

Each test is seen failing with its behaviour reverted, as the conventions
ask.

---

## 9. Decisions

The owner's decisions on the first version of this document, and what they
changed in it:

| | decision | taken | what it changed here |
|---|---|---|---|
| D1 | the contract in a new leaf crate `tuile-extension`, with `ParamType` moved into it | as recommended | — |
| D2 | sections 5b and 12 of the scene design amended: a host's extension may contribute a picture pass, under the fence of section 1 | accepted | the amendment is made in the scene design in this pull request |
| D3 | an extension declared in `define`, used as `kind: extension` with `use`/`with` | as recommended | — |
| D4 | one slot for the picture pass, in scene-linear light before the local tone; the film moves its composition there | as recommended | — |
| D5 | the first version's bytes in the frame's reservation, the world overlays' buffers with them; own participants after S0b | as recommended | — |
| D6 | WebGL2 | changed: a pass that reads the distance must run on WebGL2, and the mist must draw there | WebGL2 is part of the contract's promise. The scene distance is a colour attachment the scene's pass writes, chosen over a depth resolve; float-encoded where the device has `EXT_color_buffer_float`, 8-bit-encoded where it has not; charged, and dropped when no pass reads it; the profile's WebGL2 rules; the interval test on the GL backend and in a browser; its own lot E3, before the mist is rebuilt (section 4.6). "Refused or reported, never silent" stays only for a backend that genuinely cannot, of which none is targeted today |
| D7 | a scene names an identifier and a major version; the film records the exact build | as recommended | — |
| D8 | the uniform declared field by field, positions only in f64 | as recommended | — |
| D9 | #739 closed and redone; #747–#749 merged as they are | accepted, on condition that the rebuild reuses the contributor's code | section 7.1 maps his code piece by piece (unchanged, adapted, done by the engine instead) and keeps his authorship on the moved commits; the manifest's declared prefix lets his WGSL names move unchanged |
| D10 | an extension's data: its parameters and the `host` sources its layer names | changed in emphasis: the film first | the film's side is in the contract crate (E1); the first implementation lot proves both renderers at once (E2); the data is stated film first (baked), the interactive path as the same sources read live (section 6.4) |
| D11 | no reading of the scene's colour in the first version | as recommended | — |

One question the revision raises, with a recommendation:

| | question | recommendation | the alternative |
|---|---|---|---|
| Q1 | The scene distance target replaces #739's kept depth on WebGPU too, so the viewer has one mechanism on every backend | yes: one mechanism, and 4.1 MB resident at 1080p on a tile-based GPU against 33 MB | the kept depth on WebGPU and the target on WebGL2 only: two mechanisms for one input |

---

## 10. What this rests on

Read at `origin/main` (7725888): `CLAUDE.md`, `docs/00-vision.md`,
`docs/01-architecture.md`, `docs/20-conventions.md`,
`docs/explorations/scene-language-design.md` (whole),
`docs/explorations/scene-document-plan.md` (the lots),
`docs/explorations/budget-extensible-resource-classes.md` (the summary and
sections 1 to 2), the head of `docs/explorations/volumetric-clouds.md`;
`crates/tuile-overlay` (whole); `tuile-viewer`'s `frame_host.rs`
(`FrameHost`, `HostFrame`, `OverlayLayers`) and `embed.rs` (`ViewerHost`);
`tuile-film`'s `overlay.rs` (`Overlays`, `OverlayCamera`); `tuile-wgpu`'s
`surface.rs` (`encode_frame`, `draw_to_surface`), `host.rs` (`HostPass`),
`tone.rs`, `webgl2.rs`; `tuile-film-gpu`'s `present.wgsl`; `tuile-budget`'s
`types.rs` (`Class`), `lib.rs` (`reserve`, `reserve_frame`), `config.rs`,
`observe.rs` (`BudgetObserver`); `tuile-scene`'s `lib.rs`, `brought.rs`,
`document.rs`, `schema.rs`, `types.rs`; the `Cargo.toml` of
`tuile-atmosphere`, `tuile-sea`, `tuile-overlay`, `tuile-wgpu`.

Read in the pull requests: #739 (its description and its whole diff; now closed, its commits also in #752, whose commit list was read), #747
(its whole diff), #748 and #749 (their host-facing additions).

Not read: the bodies of the viewer's and the film's frame loops beyond the
pass order; the sea's derivation; the atmosphere's GPU half beyond its
feature; the web viewer's main-thread and worker split for where an
extension's `frame` would run in a page (on the render side, with the
renderer, is assumed). The cost figures of section 5.1 are #739's own.

`volumetric-clouds.md` proposes clouds as part of the engine's medium. This
document does not settle that question: the mist is an extension because
the owner decided it should not become engine code, and an engine cloud
model, if it comes, is engine work under that study, not an extension.
