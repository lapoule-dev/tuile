# 24 — The camera's lens, and what the budget may conclude from it

A camera in Tuile has a pose, a viewport and a field of view. This document
gives it a **lens**: focal length, depth of field and projection, the same
three in the viewer, in a film and in the scene document. It is written
before the effects because the hard part is not the blur — it is stating
what the tile selection and the graphics budget are *entitled to conclude*
when the lens changes, so that neither concludes it from a constant somebody
tuned once on one machine.

Everything below is a law with a test beside it. Where a law is cited in the
code it is cited by its number (`L-3`, `L-7`), as `docs/14` cites `D-A7`.

## 0. Two layers, and the line between them

There is no lens crate. The optics live in **`tuile-camera`**, which is
already exactly this — the render-agnostic camera, depending on `tuile-core`
and on nothing heavier — and what the selection consumes lives in
**`tuile-core`**, beside `ViewState`, because the core cannot depend on the
camera. The direction is one way, and the line between the two layers is the
units:

| `tuile-camera` — photographic | `tuile-core` — what selection consumes |
|---|---|
| focal length in millimetres | the field of view, in radians (`fovy_rad`) |
| the frame it is read against (36 × 24 mm) | — |
| f-number, focus distance in metres | [`Defocus`]: a blur radius in **pixels** as a function of distance |
| fisheye, and which mapping (equidistant, equisolid, …) | [`Projection`]: `Rectilinear`, or `Radial` — a **culling cone** and a radial scale in pixels per radian |

`tuile-camera` converts, once, in one function per row. **Nothing downstream
of the camera reads a millimetre or an f-number** — not the traversal, not
the budget, not a renderer, not the wire. The core gains no dependency and
still builds for `wasm32-unknown-unknown`; the words "fisheye" and
"aperture" do not appear in its public API, because what the core needs from
a fisheye is a cone and a scale, and what it needs from an aperture is a
curve in pixels.

The three laws that needed the core to say something new are L-7 (the blur
credit), L-8 (the cone) and L-9 (pricing by distance). The core can express
all three in its own terms; nothing here needs a back channel.

## 1. What the camera declares

```rust
// tuile-camera
pub struct Optics {
    /// The frame focal lengths are read against; the 35 mm still frame
    /// (36 × 24 mm) unless said otherwise.
    pub frame: Frame,
    /// The hole and where it is pointed; `None` is a pinhole — everything
    /// sharp, which is what every camera is today.
    pub aperture: Option<Aperture>,
    /// How directions become image points. `Rectilinear` by default.
    pub projection: LensProjection,
}
```

and, deliberately, **no focal length**, because the camera already carries
one:

### L-1 — Focal length *is* the field of view

A focal length and a field of view are one quantity in two units over a
stated frame. Tuile states the 35 mm still frame, 36 × 24 mm, because that is
the frame every focal length in photography is quoted against:

```
fovy = 2 · atan(frame.height_mm / (2 · focal_mm))
focal_mm = frame.height_mm / (2 · tan(fovy / 2))
```

`GlobeCamera` keeps `fovy`, as it does today, and `Optics` keeps the frame;
`focal_mm()` and `with_focal_mm()` are the two conversions over that one
store. There is no second copy of the focal length to drift out of step with
the first: a scene that says `focal: 200mm` and a scene that says `field:
6.87deg` compile to the same bits, and dragging the focal slider in the
viewer *is* a change of `fovy`.

The physical `f` the depth-of-field formula needs (§3) is therefore derived
from the field of view, never declared beside it.

## 2. Focal length → field of view → how finely the selection divides

### L-2 — A lens changes how finely the world is divided, never how much of it is kept

The screen-space error already carries the field of view:

```
sse = geometric_error · (viewport_px.y / scale) / (depth · 2 tan(fovy/2))
```

so halving the field of view — doubling the focal length — doubles every
tile's screen-space error at the same depth, and the traversal descends one
more level per doubling of the focal length. A telephoto asks for finer
tiles over a narrower field; a wide angle asks for coarser ones over a wider
one. That is the whole of the focal length's effect on selection, and it was
already true before this document: nothing is added for it, which is the
point. What this document adds is the obligation **not** to add anything
else — no per-focal constant, no "telephoto mode", no clamp.

Culling follows the field of view exactly as it already does
(`ViewState::perspective` widens the angle by `CULL_MARGIN` and builds the
frustum from it). Changing the focal length changes the frustum because it
changes the field of view, and for no other reason.

### L-3 — At a fixed screen-space error, the tile count on screen does not depend on the focal length

This is the law the budget is entitled to rely on, and it is why the focal
length needs no budget adaptation at all.

Take a plane of ground at depth `d`, a viewport `w × h`, a maximum
screen-space error `E`. Write `t = tan(fovy/2)`.

* The ground the screen covers at depth `d` is `2 t d` high and
  `2 t d · w/h` wide: its **area grows as `t²`**.
* A tile is refined while `g · h / (d · 2 t) > E`, so the coarsest tile the
  selection accepts has geometric error `g = 2 E t d / h`, and a tile's
  ground extent is proportional to its geometric error: the **tile area also
  grows as `t²`**.
* The count is the ratio. **It is invariant in `t`.**

So a 200 mm lens and a 14 mm lens select the same number of tiles for the
same screen, at the same cost in bytes, and the graphics budget's ceilings
need no term in the focal length. What changes is *which* tiles, and how deep
in the tree they sit.

**What the budget may size against.** A selected tile's error is at most
`E · 2 t d / h` and, because a level halves it, at least half that; its
ground extent is its error. So the screen — `2 t d` across, widened by
`CULL_MARGIN` for culling — holds at most

```
(2 · (h / E) · (1 + CULL_MARGIN) + 2)²      tiles
```

and that expression has **no `t` in it at all**: it is a function of the
viewport and the error alone. Measured over 14 mm to 600 mm at 1024 px and
`E = 16`, the count sits between 7 744 and 25 600 against a ceiling of
26 244, with the longest lens costing no more than the shortest.

The spread inside the bound is a **factor of four, once, and it is the
quadtree's and not the lens's**: a quadtree can only halve, so one screen is
covered by `n²` tiles or by `(2n)²` and nothing between, and where a field of
view falls across a cell boundary decides which. That is why the bound above
carries its factor of 2, and why the law is stated as *bounded with no
trend* rather than as equality. A budget that grew with the focal length
would show as a factor of 43, not of 4.

Two consequences the budget does feel, and which are bounded, not quadratic:

* **The ancestor chain grows by one tile per branch per doubling of the
  focal length.** A tile is reachable only through its ancestors, which the
  budget protects as `Protection::Chain`; `k` more levels is `k` more
  protected ancestors per drawn branch. Logarithmic in the focal length, and
  measured by the simulation rather than assumed.
* **A change of focal length invalidates the whole cut.** Every drawn tile
  moves `k` levels, so racking the focal from wide to long costs what a
  flight of the same angular extent costs. A continuous focal change is
  therefore a *motion* as far as the preload is concerned, and the camera
  reports it as one — which is also what keeps a rack from going black:
  the coarse ancestors a telephoto is refining away from are exactly the
  ancestors it still has resident, so the frame is served by the chain while
  the finer cut arrives, never by nothing.

### L-4 — A camera with no lens draws exactly what it draws today

`Optics::default()` is the 35 mm frame, `aperture: None`,
`projection: Rectilinear`. A `ViewState` built from it equals, field by
field and bit for bit, one built without a lens at all: the same frustum, the
same `sse_numerator_px`, the same `sse_denominator`, the same `cos_corner`,
the same selected set on every fixture. `ViewStateParams` carries the lens's
two core-side terms behind `#[serde(default)]`, so a tape or a wire message
recorded before lenses existed decodes to the same view it always did.

This is asserted by test, not by inspection, and it is the first thing any
lens change must keep.

## 3. Depth of field → a blur radius in pixels → how much coarser a tile may be

### L-5 — The camera turns a hole into a curve in pixels

```rust
// tuile-camera — photographic
pub struct Aperture {
    /// The f-number: f/2.8 is `2.8`. The hole is `focal / f_number` wide.
    pub f_number: f64,
    /// Where the lens is focused, metres from the eye; `f64::INFINITY` for
    /// a lens focused at infinity.
    pub focus_m: f64,
}
```

The thin lens gives the diameter of the blur circle a point at distance `d`
leaves on the sensor, for a lens of focal `f` focused at `s`, all in metres:
`(f/N) · f · |d − s| / (d · (s − f))`. The sensor's pixels per metre is
`focal_px / f`, so in logical pixels the blur is **affine in `1/d`**, and
that is the form the core is given:

```rust
// tuile-core — what selection consumes
pub struct Defocus {
    /// Pixel·metres. The blur of a point one metre away, were the lens
    /// focused at infinity.
    pub near_px_m: f64,
    /// Pixels. The blur of a point infinitely far away.
    pub far_px: f64,
}

L-5:   blur_px(d) = |near_px_m / d − far_px|
```

with, from the camera,

```
near_px_m = focal_px · f · s / (N · (s − f))        far_px = focal_px · f / (N · (s − f))
near_px_m = focal_px · f / N                        far_px = 0             (s = ∞)
```

Two numbers, both already in pixels, exact for a finite focus *and* for a
focus at infinity, with no special case at the call site: the curve is zero
at `d = near_px_m / far_px`, which is the focus distance, rises on both sides
of it, and tends to `far_px` far away. `Defocus::NONE` is `(0, 0)` — a
pinhole. The core never hears "f/2.8"; the camera does the one division.

### L-6 — A tile's blur is the *least* blur anywhere on it

A tile spans a range of distances, and the blur is not monotone: it has a
zero at the focus distance. The blur credited to a tile is therefore the
smallest `blur_px` over its range `[near, far]`, which is `blur_px`
evaluated at the point of that range closest to the focus distance:

```
blur_tile = blur_px(clamp(focus, near, far))
```

A tile that straddles the focus plane gets **zero** credit and is selected
exactly as a pinhole would select it. This is the conservative choice, it is
the only one that cannot soften something the picture shows sharp, and it is
what makes a focus pull safe: the tile in focus is the sharp one, always.

### L-7 — Blur buys coarseness, bounded; it never buys coverage

A blur of radius `c` pixels destroys detail finer than `c` pixels, so a tile
blurred by `c` may be served with that much more error:

```
L-7:   admitted(c) = min(E + c, E · BLUR_RELIEF_MAX),   BLUR_RELIEF_MAX = 4
```

with `E` the configured `maximum_screen_space_error`. Four times the error is
two levels coarser, and that is the cap: L-5 is a thin lens over a tile's
range of distances, not a measurement of the pixels, and past two levels the
estimate is no longer worth the detail it gives away.

Three properties of this rule matter more than its shape, and each is a test:

* **`admitted(0) = E` exactly.** A pinhole, or a tile in focus, is selected
  bit for bit as today. Continuous in `c`, so a focus pull does not step.
* **It only ever raises the admitted error.** The traversal then refines
  *less*, so the cut it returns is at or above the pinhole's cut: every tile
  the pinhole would have drawn has an ancestor-or-self in the lens's
  selection. **No region loses coverage, not one tile, not one frame** —
  which is the rule of `CLAUDE.md` restated in the only form a test can
  check. Out of focus is coarser ground, never absent ground.
* **It touches the screen-space error and nothing else.** The aperture does
  not enter the culling volume, the near plane, the horizon test or the
  priority. An out-of-focus tile is as visible, as protected and as urgent as
  a sharp one; it is only bigger.

What this buys back: the long end of the focal range is where a shallow depth
of field bites, because `near_px_m ∝ focal_px · f` and, at a fixed frame,
`focal_px ∝ f` — so the blur of a point at a given distance **grows as the
square of the focal length**, while L-3 says the tile count does not grow at
all. A long lens at f/2 therefore gives back detail over most of its frame; a
wide lens at f/2 gives back almost none, because almost everything in its
frame sits past the hyperfocal distance. The measured figures belong in the
pull request that lands this, from `budget-sim`, not here.

## 4. Fisheye → the frustum is not a frustum

### L-8 — A radial projection is culled by a cone, conservatively

```rust
// tuile-camera — photographic
pub enum LensProjection {
    Rectilinear,
    Fisheye { mapping: Fisheye, half_angle_rad: f64, circle: ImageCircle },
}
pub enum Fisheye { Equidistant, Equisolid, Stereographic, Orthographic }
/// Where the image circle meets the frame: the two shapes a fisheye is made in.
pub enum ImageCircle { Inscribed, Diagonal }

// tuile-core — what culling and selection consume
pub enum Projection {
    /// A plane: points divide by depth, the field is a frustum.
    Rectilinear,
    /// A sphere: points divide by distance, the field is a cone.
    Radial { half_angle_rad: f64, focal_px_per_rad: f64 },
}
```

**The mapping is named the way a lens names it**, and it is not a number to
turn up. There are four, and a person picks one for what it keeps:

| mapping | `r(θ)` | keeps | reaches |
|---|---|---|---|
| equidistant | `f · θ` | angle per pixel | 360° |
| equisolid | `2f · sin(θ/2)` | solid angle per pixel (equal area) | 360° |
| stereographic | `2f · tan(θ/2)` | angles between lines (conformal) | < 360° |
| orthographic | `f · sin θ` | the sphere seen from infinity | 180°, and no further |

The rectilinear mapping `r = f · tan θ` is the absent fifth, and the reason
this section exists: `tan(π/2)` is not a number. That is not a numerical
accident to be clamped around — it is what a plane *is*, and it is why no
amount of widening the existing path reaches a fisheye.

**`ImageCircle` is the other declaration, and it is not a crop.** `Inscribed`
is a *circular* fisheye: the image circle sits inside the frame's shorter
side, the whole field is in the picture, and the frame's corners are outside
the lens's image. `Diagonal` is a *diagonal* (full-frame) fisheye: the circle
sits on the frame's diagonal, the frame is filled corner to corner, and the
stated field is reached only at the corners.

What lies outside the image circle is **not ground that went missing**. The
rule in `CLAUDE.md` is about ground, and every direction *inside* the circle
is inside the cone, so it is selected, so it is drawn. A person who wants no
blank frame at all asks for `Diagonal`, and there is none.

Beyond a 180° field a rectilinear projection does not exist, and a frustum of
four side planes cannot bound a field wider than 180° at all: the planes pass
through the eye, so four of them bound at most a wedge. What replaces the
frustum is the shape the field actually is — **a cone about the forward
axis**, of the lens's half angle, widened by `CULL_MARGIN` like every other
field of view and clamped to the whole sphere:

```rust
pub struct Cone { apex: DVec3, axis: DVec3, half_angle_rad: f64 }
```

Culling is then a sphere–cone test, which is exact for a sphere and, through
a volume's bounding sphere, conservative for an oriented box:

```
v = centre − apex;   D = |v|
inside if D ≤ r                                   (the eye is in the volume)
else   if acos(v·axis / D) − asin(min(1, r/D)) ≤ half_angle
```

`false` only when the volume is certainly outside the cone, never otherwise.

**Nothing inside the image is culled.** A point is in the image exactly when
the angle between its direction and the axis is at most the half angle; for a
volume of radius `r` at distance `D` holding such a point, the angle to the
volume's centre is at most `half_angle + asin(r/D)`, which is what the test
admits. The tests discharge this rather than the prose: they sample the field
densely — directions over the whole cone, distances over ten decades, volumes
from a metre to a continent — and assert that every volume holding an
in-image point survives the cull, for half angles from 30° to 180°.

So that this law has one place to live, culling moves behind
**`ViewState::sees(&volume)`**. Every caller that wrote
`volume.intersects_frustum(view.frustum())` asks the view instead, and the
view decides by its projection. `ViewState::frustum()` stays, for the
renderers that need planes; for a rectilinear view `sees` is exactly the
frustum test it replaced — bit for bit, by test.

### L-9 — A radial projection prices by distance, not by depth

The existing rule — price a tile's screen-space error at its nearest *depth*,
not its distance — follows from the perspective divide: a rectilinear
projection divides by depth, so two patches at one depth draw the same size
wherever they sit across the screen. A radial projection does not divide by
depth. It maps a *direction* to a radius, so a patch's drawn size depends on
its **distance** and on nothing else, and the right price is the distance:

```
L-9:   sse_radial = geometric_error · focal_px_per_rad / distance
```

This removes, rather than adds, the machinery a fisheye would otherwise need:
no `cos_corner` floor (there is no corner — the field is radial), and no
straddling case (a distance is never negative).

The scale is in **pixels per radian**, and it is the largest scale the image
has anywhere — the larger of the two the mapping stretches by, maximised over
the field. A radial mapping stretches the image in two directions that
differ: *radially* (`dr/dθ`) and *tangentially* (`r/sin θ`, the azimuthal arc
an angle subtends).

```
                 r(θ)           radial dr/dθ      tangential r/sinθ   largest over [0,θmax]
equidistant      f θ            f                 f·θ/sinθ            θ/sinθ       at the rim
equisolid        2f sin(θ/2)    f·cos(θ/2)        f/cos(θ/2)          1/cos(θ/2)   at the rim
stereographic    2f tan(θ/2)    f/cos²(θ/2)       f/cos²(θ/2)         1/cos²(θ/2)  at the rim
orthographic     f sin θ        f·cos θ           f                   1            flat
```

Stereographic's two agree because it is conformal; that is what conformal
means, and it is the check that the column is right.

> **Corrected, 2027-01-01.** This table previously gave the tangential scale
> of the equidistant and the equisolid mappings as `f·sinθ/θ ≤ f` and `≤ f`,
> which are the reciprocals. The rim of a fisheye is *magnified*
> tangentially, not reduced, and the law's own stated intent — the largest
> scale over the field, so no part of the frame is under-refined — needs the
> larger of the two. The radial column was right. Measured in
> `tuile_camera::optics`'s tests.

**At the centre all four scales are exactly `f`**, which is what makes `f`
the reference the price is stated against. With the image circle fixed by
`ImageCircle`, `f` follows from the half angle and the viewport — `f =
radius_px / (r(θmax)/f)` — and nothing else is declared.

### The cap, and why there is one

Taking the largest scale over the field makes the error an upper bound on
what the image shows anywhere, so no part of the frame is under-refined — the
same reasoning `ViewState::from_fov` already uses when it takes the sharper
of a headset eye's two axes. Applied without a bound it is ruinous, and in
two ways that the table above makes plain:

* `θ/sin θ` and `1/cos(θ/2)` **diverge** as the field approaches 360°. There
  is no finite price at all.
* `1/cos²(θ/2)` at a 340° stereographic field is **131**. Pricing every tile
  at the rim's scale refines the middle of the frame — where most of the
  picture is — for detail only the rim could ever show.

So:

```
L-9:   focal_px_per_rad = f · min(largest stretch over the field, RADIAL_STRETCH_MAX)
       RADIAL_STRETCH_MAX = 4
```

Two levels, capped at four for the same reason `BLUR_RELIEF_MAX` is (L-7):
past two levels the estimate is no longer worth what it gives away. What it
gives away here is the rim of a very wide field, **under-refined rather than
absent** — the cone still selects it (L-8), so it is coarser ground and never
no ground.

### What a fisheye costs the selection

It is the one of the three that costs, and it costs a great deal, because the
field is the cost. A 180° fisheye from any altitude holds the whole visible
hemisphere, horizon included, where a 35° lens holds a patch. L-3 does not
rescue it: L-3 compares two rectilinear fields at the same screen-space
error, and a radial focal in pixels per radian is not a rectilinear focal —
the count grows with the solid angle the frame covers, which is the whole
point of the lens.

**It is not bounded by the expression L-3 bounds a rectilinear view with**,
and this document said it was until the test measured otherwise: at a 180°
field, 1024 px and `E = 16`, a fisheye selects **30 004** tiles against L-3's
ceiling of **26 244**. The reason is structural and not a matter of slack.

> L-3's ceiling holds because a **frustum's footprint on a plane is
> bounded**. A 180° cone's is not — it reaches the horizon. So a radial
> field's count is not a function of the viewport and the error; it is
> quadratic in the scale over the error, as the rectilinear one is, and
> **logarithmic in the depth range the field spans**:
>
> ```
> N ≈ 2π · (f/E)² · ln(d_far / d_near)
> ```

What holds a fisheye finite on a globe is therefore not an expression in the
viewport but the **horizon and the `Occluder`**: `d_far` is where the ground
stops, and on a planet it stops. Measured on the plane the other laws are
measured on, at 1024 px and `E = 16`, looking straight down from 4 km:

| field | tiles |
|---|---|
| 30° | 6 416 |
| 60° | 8 224 |
| 90° | 13 984 |
| 120° | 18 736 |
| 180° | 30 004 |

**A factor of 4.7 from 30° to 180°**, where a focal length over a factor of
43 in field costs nothing (L-3). That is the difference between a lens and a
mapping, and it is what a budget must be told.

### How a renderer draws it — not a law, a recorded decision

`§6` says the pixels are a renderer's business, and they are: a renderer that
draws neither a blur nor a curve still selects correctly under both, which is
what makes the laws above testable on their own. But the choice has been made
once and badly before, so it is recorded here rather than rediscovered.

**The cheap route is a trap.** Projecting vertices nonlinearly in the vertex
stage — computing `θ` per vertex and placing the clip position at `r(θ)` —
costs nothing and is wrong, because rasterisation interpolates *linearly
between vertices*. A straight edge that should bow in the image stays a
straight segment on screen, and the error is the sagitta of the arc, which is
quadratic in the edge's angular length. The ground's grids are fine enough to
hide it. Nothing else is: the backdrop shell is a handful of triangles, the
sky is a full-screen triangle with no interior vertices at all, a 3D Tiles
b3dm building is a box, and a splat is a quad. Those are precisely the
surfaces a person looks at. It also fails outright where `θ` passes the
mapping's limit inside a single triangle — a triangle spanning the eye has
vertices whose image radii are on opposite sides of the rim — and it cannot
clip, because there is no plane to clip against.

**The route taken is cube faces and one remap.** Render the scene into six
ordinary 90° frustums — the existing draw loop, the existing pipelines, the
existing depth buffer, per face — then one full-screen pass that, for each
output pixel, reads its radius `ρ` in the image circle, inverts the mapping
to `θ = r⁻¹(ρ · r(θmax))`, builds the direction, and samples the face that
direction lands on. It is **exact for any geometry**, because the curvature
is applied per *pixel* and not per vertex, and it is indifferent to how
finely anything is tessellated.

The faces are a drawing device and nothing else. **Selection is not done per
face**: one radial view, one cone, one traversal. Six face views would be six
frustum culls per tile instead of one cone test, and — worse — six *different
forward axes*, so the depth each face prices by would differ across a seam
and the chosen level would step there, visibly, in a straight line down the
picture. L-9 exists precisely to remove that: priced by distance, the level
changes in rings about the eye and a seam is not a place.

**How many faces, and what they cost.** A 90° frustum's inscribed cone is
45°, so:

| half angle `θmax` | faces |
|---|---|
| ≤ 45° (a 90° field) | 1 |
| ≤ 90° (a 180° field) | 5 — the back face holds nothing |
| > 90° | 6 |

A face must be rendered finely enough that the remap never magnifies: a face
of `N × N` resolves `N/2` pixels per radian at its own centre, which is its
worst place, so `N = 2 · focal_px_per_rad` suffices everywhere. That gives
the counter-intuitive shape of the cost, which is worth stating because it
reads the other way round:

| field, on a 1440 × 900 window, circle inscribed | faces | face side | shaded pixels vs the window |
|---|---|---|---|
| 90° | 1 | 1146 | ≈ 1.0 × |
| 180° | 5 | 576 | ≈ 1.3 × |
| 360° | 6 | 286 | ≈ 0.4 × |

**The pixel cost peaks near 180° at about 1.3× and falls as the field
widens**, because a wider field crams more world into the same disc and
therefore needs less resolution per face. What does *not* fall is the number
of passes: six pass encodings, six sets of uniforms, six depth clears. That,
and not the pixels, is what a frame rate feels.

**The seams.** A seam between two faces is a seam in *sampling*, never a gap
in coverage: the six faces tile the sphere exactly, with no direction
belonging to none of them, so every pixel inside the image circle reads from
exactly one face and no pixel reads from nothing. A face that is not ready is
not a hole either — the faces are rendered from one selection, with one set
of resident tiles, so a face cannot be "behind" another. What a seam can show
is a one-texel discontinuity in filtering, which is handled by clamping the
sample to the face's interior and reading the adjacent face's edge texel for
the other side.

### What a fisheye still cannot do

* **It does not cast.** `ViewState::casting` sweeps six planes toward the sun
  to pick up the relief that shades what the frame shows; a cone has no
  planes and no far bound, and a box holding "what stands between this ground
  and the sun" is not a shape a field of up to 360° has. A radial view keeps
  its own cone and casts nothing extra, exactly as a view whose sun is below
  the horizon does. The cost is a shadow from a caster *outside* the image;
  what is in the image is selected by the cone and still shades. No ground
  goes missing for it.
* **It does not compose with an aperture** (§6, unchanged): L-5 is written
  for a rectilinear focal.
* **It is not off-centre.** The mapping stays on the forward axis; a shifted
  fisheye is not a thing lenses do.
* **It does not replace a rectilinear lens near the axis** — it very nearly
  *is* one, which is the test that the scale is right, and a reason to say
  plainly that a narrow fisheye buys a person nothing but a name.

## 5. Where a lens is said, and changed

The same three in every mode, because the conversion lives in `tuile-camera`
and the modes are its callers:

* **the viewer** — part of the camera, changed **live**: the focal length,
  the f-number and the focus distance are continuous controls a person drags
  and sees in the frame at once, and the projection is a choice, in the
  viewer's existing menu idiom beside imagery and atmosphere. A change takes
  effect on the next selection, with no relaunch and no setting file; it is
  kept between sessions like the other menu choices; and it is named in the
  `tuile://` ask surface and the app's scripting dictionary, so a framing can
  be reproduced.
* **a film** — baked with the view, per frame, so a focus pull and a focal
  rack animate like a pose.
* **the scene document** — `camera { lens { focal: 85mm, aperture: f/2.8,
  focus: 400m } }`, compiled to the same `Optics`.
* **a host's renderer** — reads `Projection` and `Defocus` off the view, as
  it reads the pose.

**Nothing here is a restart, and nothing is per-device.** Every one of the
four values is continuous or a choice, live, and derived from the camera
rather than from a constant the build picked: L-3 is what makes that safe to
offer, because a focal slider that cost tiles in proportion to its travel
could not be a slider at all.

## 6. What this document does not settle

* **The pixels.** How a renderer *draws* the blur (a gather at the resolve,
  a scatter, a two-layer split) and how it draws a radial projection (a
  nonlinear vertex stage, a cube map and a remap) are a renderer's business
  and are not laws: a renderer that draws neither still selects correctly
  under both, which is what makes the selection laws testable on their own.
* **Breathing, distortion, vignetting, chromatic aberration, bokeh shape.**
  A lens here is a field, a hole and a mapping; it is not a simulation of
  glass.
* **Tilt and shift.** The projection stays centred on the forward axis. An
  off-centre lens is `ViewState::from_fov`'s business, which already exists
  for a headset's asymmetric eye.
* **A fisheye with an aperture.** L-5 is written for a rectilinear focal; the
  two compose arithmetically, but nothing tests the combination against a
  picture, and no mode asks for it yet.
