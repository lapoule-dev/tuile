## feat(tape): fly a camera through waypoints, its curve, look and speed made from them

**Base:** main c6fe50ae. This PR is independent of any other PR: it touches only `crates/tuile-tape` (6 files, +1388/−6).

`tuile-tape` had one free movement, `travel`: a straight chord, at rest at both ends, with a fixed look. This adds `path`. The caller gives waypoints, each with a place, a look and, optionally, a speed. The tool builds the camera curve from them: a curve through every place, a look that passes through every waypoint's heading and pitch, and a speed law over the curve's arc length that lasts exactly the duration asked for.

```text
tuile-tape path <out.mcap> <seconds|natural> <fps> <fovy-deg> <start-utc|none> <waypoint> <waypoint> [<waypoint>...]
waypoint = <lon>,<lat>,<height>:<heading>,<pitch>[:<speed m/s>]
```

The first and the last waypoints state a speed, 0 for a camera at rest. A waypoint between them may state one, and then it is above 0, because a camera does not stop on its way. The tool prints the length, the natural duration and the speed factor.

### The law

**The curve** is a cubic Hermite in the chord length between the places. It is built the way a travelling's chord is: the feet of the places on the ellipsoid are interpolated, each point is brought back onto the ellipsoid, and the height over the ellipsoid is interpolated beside it. Two waypoints therefore give exactly `travel`'s chord.
- Feet: **Bessel slopes**, the slope of the parabola through each key and its two neighbours. They are linear in the values, so the curve does not depend on the axes. Next to a short leg, the short leg sets the slope.
- Height: **monotone slopes** (Fritsch–Butland, the usual `pchip`). Between two places at one height the curve stays exactly at that height, and it never goes below the lower of two neighbouring places. That matters for a shot that ends low over water, and for a level travelling on a square before a rise.
- Why the closed routes' Catmull–Rom (the `splines` crate's) is not kept for the open path: its tangent `(P₊ − P₋)/(t₊ − t₋)` lets the long leg set the slope beside a short one. On the test shot (14 m level on the square, then a climb), the crate's formula computed off-builder gives a **1.51 m dip** below 198.5 m and a 0.42 m sideways bow on those 14 m. With Bessel feet and monotone height, the same 14 m stay exactly level and bow 1.9 cm sideways.
- Both curves are still **evaluated by the `splines` crate**: each key is a Bézier key whose handles sit a third of the interval away along the slope, which is exactly the Hermite. `ClosedSpline` is untouched. What this PR adds is a choice of slopes (`path::bessel_slopes`, `path::monotone_slopes`, about 15 lines each), not a second spline evaluator. No established small crate provides the `pchip` slopes; the only one found is scirs2, a whole scientific stack.

**The look**: heading and pitch are monotone cubics of the distance flown, through every waypoint's value.
- A heading held between two waypoints is held exactly, and a turn never swings past either end.
- The look from a place does not depend on how fast the camera gets there.
- Headings are unwrapped the short way. Half a turn between two neighbours has no short way and is refused: put a waypoint between them.
- The picture's up is the look raised by a quarter turn, which is defined straight down too.

**The speed**: between two speed keys, the speed goes from one to the other as a half cosine in time. This is `travel`'s ease, generalised: the acceleration is zero at each key, so neither the speed nor the acceleration jumps. A leg lasts its arc length over the mean of its two speeds, in closed form. The total of the legs is the natural duration.

**The duration**: as in `travel`, the film lasts `round(seconds × fps)` frame intervals. Every speed is multiplied by one factor, k = natural ÷ actual duration.

Why relative speeds, scaled by one factor (three lines):
1. An operator states speeds (cruise at 2.42 m/s, 30 m/s over the roofs), not arrival times on a curve whose length only the tool can measure.
2. Multiplying every speed by k divides every time by k, so any duration is hit exactly, in closed form.
3. The shape (slow, accelerate, cruise, rest) is the ratios between the speeds, and k keeps them.

`natural` asks for the natural duration rounded to the frame, so the stated speeds hold to within half a frame (|k − 1| ≤ 0.5/steps) in a single run.

**Measuring the curve**: arc length is measured on the real ECEF positions. The table has as many intervals in all as the film has frames, at its stated speeds over the chords or at the duration asked for if that gives more frames, shared among the legs by length, with at least one per leg. It is derived from the film, not tuned. The curve parameter as a function of arc length is a monotone C1 cubic through the table, and the eye is always evaluated on the true curve.

Everything is f64 and glam. The output is deterministic. There is no flag, switch or environment variable.

### Tests

Each test was seen red: its patch was applied on the builder (`git apply`), the test failed, and the patch was reversed. The patches are kept outside the tree. Focused run 20261203-141803: 68/68 green, clippy `-D warnings` clean, all 14 red checks failed as expected.

| test | what it holds | red patch → how it failed |
|---|---|---|
| `waypoints::two_waypoints_lie_on_a_travelling_s_chord` | two waypoints, one look: every frame within 1 µm of `travel`'s chord at `travel`'s height, with the look as asked | eye raised along the geocentric radial instead of the ellipsoid normal: 0.83 m off |
| `waypoints::rest_cruise_rest_flies_as_a_travelling_does` | keys 0, V, V, 0 at `travel`'s ease ends: the same 601 frames as `travel`, within 0.1 mm | linear speed ramp instead of the half cosine: 8.3 mm at frame 1 |
| `waypoints::the_curve_goes_through_every_waypoint_with_its_look` | position (1 µm), heading and pitch (1e-9°) at every waypoint | look keyed on chord length instead of arc length: 90.15° at waypoint 2 |
| `waypoints::no_velocity_steps_anywhere` | the largest second difference of position, heading and pitch quarters when the fps doubles (measured 0.252, 0.251, 0.252; bound 0.35) | every key's incoming slope set to zero, i.e. a velocity step at every key: 0.397 |
| `waypoints::the_speeds_are_scaled_to_the_duration_asked` | at the natural duration and at half of it: whole frames, first and last frames on the end waypoints, every key's speed is its stated speed × k (1e-6), at rest at the end | durations not divided by k: waypoint 1 at the wrong speed |
| `waypoints::at_its_natural_duration_the_speeds_hold` | `natural`: steps = round(natural·fps), \|k − 1\| ≤ 0.5/steps, 2.42 m/s measured on the square | natural rounded up to whole seconds: steps differ |
| `waypoints::a_level_run_stays_level_and_holds_its_look` | the first 14 m of the test shot: height 198.5 m within 1 µm, heading 81.5° and pitch 0° within 1e-9° | Bessel slopes on the height: 198.4997 m (a dip) |
| `waypoints::headings_turn_the_short_way` | 170° → −170° passes through 180°; `turn` returns ±20° and refuses exactly 180° | headings not unwrapped: the middle frame looks at 0° |
| `waypoints::the_same_path_writes_the_same_bytes` | two writes of one path give identical MCAP bytes | field of view perturbed by the wall clock's nanoseconds: the bytes differ |
| `waypoints::waypoints_are_read_from_words_and_wrong_paths_refused` | parsing, plus refusal of: one waypoint, a missing end speed, an interior stop, a negative speed, one place twice, half a turn, pitch > 90°, 0 s, fovy 180°, rest to rest with nothing between | interior speed 0 allowed: "a stop" accepted |
| `path::a_hermite_has_the_stated_value_and_slope_at_each_key` | value and left/right slope at each key, clamping outside | handles at a half instead of a third of the interval: slope 0.75 for 0.5 |
| `path::monotone_slopes_never_overshoot` | the curve stays between neighbouring keys; Bessel on the same data dips (so the test can see a dip) | Bessel slopes in `Hermite::monotone`: 198.4975 between two 198.5 keys |
| `path::bessel_slopes_are_a_parabola_s` | exact on a parabola, a line's on a line, two keys → the secant | the weights of the two secants swapped |
| bin `path::a_path_is_read_from_its_words` | the word layout, `natural`, `none`, and the refusals | `check()` dropped from `parse` |

**Two tests were corrected between the first and the second focused run. The law did not change.**
- `rest_cruise_rest…` first compared against a travel climbing 300 → 200 m, and was 1.0 mm off at frame 87. `travel`'s cruise is even in chord fraction, not in distance: its speed changes by Δh/R = 100 m / 6.4e6 m ≈ 1.6e-5 over the climb, which puts its frames millimetres from a law that is even in distance. The comparison is now level, at a tolerance of 0.1 mm.
- `the_speeds_are_scaled…` first compared k against the natural duration of a *different* plan (`natural` against `Seconds(natural)`). The two plans measure the curve at different resolutions, so their natural durations differ around the 1e-9 level, and the 1e-12 check failed. The test now uses the plan's own natural duration.

### Runs

- **Focused** (tuile-tape tests, clippy, red checks): run 20261203-141803 on 1e12dad3, the stash of the first commit 8be95adb plus the red patches staged. 68/68 green, `clippy -p tuile-tape --all-targets -D warnings` clean, all 14 red checks failed as expected.
- **Whole workspace**: run 20261203-155135 on commit 16168cea. That commit is the same tool change, then stacked on main f6994b71 + `fix/film-lists-absent-tiles` 5d6df3ef + `feat/night-lights-lane` 43a40a2a.
  - `test`: exit 100. 2986 of 2987 passed, all 68 tuile-tape tests among them. The one failure is `tuile-wgpu::readback_ring recording_a_frame_costs_the_frame_little` (a p95 frame-time bound: 19.4 ms on the shared builder). That test is outside this crate and does not depend on it.
  - `doc`: exit 0.
  - `rustdoc`: cut short: the builder's BuildKit connection was reset mid-step.
  - `budget`, `clippy`, `wasm`: not reached.
- After that run, the commit was rebased onto main c6fe50ae alone (now db4e3616) with no conflict; `cargo fmt --all --check` is clean. **The rebased tree has not been run on the builder: the PR's CI checks judge it.**

### What the tests do not cover

- **Acceleration is continuous only along the path.** The speed law's acceleration is continuous, but the curve is C¹: curvature, and so the sideways acceleration, can step at a waypoint. The same holds for the look's angular acceleration. Neither is tested.
- **The acceleration is zero at every speed key** (the half-cosine law). A long climb through several speed keys therefore accelerates in waves. Leave the speed off the intermediate waypoints to make one ramp.
- **A Hermite bows between waypoints.** Monotone height keeps every leg between its two end heights. The feet (Bessel) can bow sideways: 1.9 cm on the test shot's first 14 m (computed, not tested), more beside a sharp turn. A sideways bound is not tested.
- **Arc length is a polyline through the table.** It underestimates the true arc by (κh)²/24, a smooth bias of the order of 1e-8 on these shots. The table follows the film, so a stated duration a little different from the natural one measures the curve slightly differently (≈1e-9 on the natural duration).
- **A curve that stalls** (a waypoint whose two neighbours lie exactly back along one line, at a height summit) is refused. A *near* hairpin is accepted and turns sharply; nothing tests how sharply.
- **Only through the public frames**, never in a renderer. No tape has been rendered and looked at in this PR; the first real tape is written separately.
- **Determinism** is tested by writing twice in one process. A different platform or toolchain is not covered (f64 transcendental functions come from the platform's libm).
- Legs are limited to `travel::MAX_ANGLE_DEG` (10°) each. Paths over the poles are not tested.
