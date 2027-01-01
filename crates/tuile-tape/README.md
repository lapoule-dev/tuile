<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# tuile-tape

Record a camera path, then fly it again exactly.

Some defects only appear after a particular sequence of gestures. The one
that produced black ground in the globe viewer took a zoom in, a zoom out, a
zoom in, a rotation, a tilt, more rotation and a zoom out, in that order,
over one specific lake. Reproducing that by hand costs a minute and lands
somewhere slightly different every time, which is no basis for deciding
whether a change helped.

So the camera is recorded, not the gestures: one row per frame holding the
eye, where it looks, which way is up, and the field of view. Those seven
numbers are the complete determinant of a frame, so replaying them drives
the render and the traversal from what the session actually used, with no
interpretation in between.

# Why MCAP

Because a session is not only a camera path. What has to be captured to
diagnose a render is the pose **and the picture it produced**, on one
timeline — two files means two clocks and no way to say which frame went
with which pose. MCAP is a container for exactly that: several channels, one
time base, and it streams, so a reader can open a file whose writer died.

It cost something to move here from Parquet, and the thing it cost is worth
naming: an `f64` written to Parquet comes back bit-identical, and a globe at
a metre of altitude does not survive rounding — shave the last digits off an
ECEF position and a replay is flying a different path while claiming to
reproduce one. So the camera is written with Rust's shortest round-trip
formatting, which is exact for `f64`: every value read back is the same
bits. That is a property this crate must keep, and a test holds it.

# Rendering-agnostic

This crate knows nothing about any camera type or any renderer: [`Frame`] is
seven numbers. A host converts its own camera in and out, which is a line
each way, and keeps this out of its dependency graph.

```no_run
use tuile_tape::{Frame, Tape};

// Record.
let mut tape = Tape::recording("path.mcap")?;
tape.push(Frame { position: [0.0; 3], direction: [0.0, 0.0, -1.0], up: [0.0, 1.0, 0.0], fovy: 1.0 });
tape.finish()?;                     // flushes and closes

// Replay.
let mut tape = Tape::replaying("path.mcap")?;
while let Some(frame) = tape.next_frame() {
    // drive the camera from `frame`
}
# Ok::<(), tuile_tape::TapeError>(())
```

# A session, recorded

A tape can carry a whole interactive session ([`session`]): beside each
frame's camera, the wall and scene clocks it was drawn at, its viewport and
render origin (`/viewer/frame`), what the atmosphere lit it with
(`/viewer/sky`), the input before it (`/viewer/input`), what the host and
the viewer did, in a few words each (`/viewer/notes`) — and the picture the
viewer drew, as it was on the screen (`/frame`, `foxglove.CompressedImage`,
JPEG or PNG), carrying the index of the frame it shows. The viewer writes
one with `--record <file.mcap>`; `session::read` and
`session::for_each_picture` read it back, every number to the bit. The
camera and the clocks are what a replay needs to put the renderer back at any
frame; the pictures are what was seen. `tuile-record` makes a film, a
Parquet sidecar and a diagnosis of one.

A tape on disk — a trajectory, a desktop's session or trace — is opened with
`Tape::recording`, its chunks compressed. A host with no file to record
into, a page, records with `Tape::in_memory` and gets the bytes back from
`Tape::finish_in_memory`: the same format, its chunks **not compressed**, so
that a reader built without zstd — a page's wasm module has no C to link it
against — opens it. `Tape::held_bytes` says how much such a tape holds, for
the host to bound it. Every reader has a form that takes bytes
(`Tape::replaying_bytes`, `session::read_bytes`, `messages_in`, …), so a
tape handed to a page is read where it is.

[`scan::picture_stats`] measures a picture against the camera that drew it:
the sky's and the ground's mean luma, the star-like points, the black pixels.

## A path at a height above ground

A tape knows no terrain, so a path that flies low over relief is resolved
before it is written. A waypoint may state `agl=<metres>` in place of a height
over the ellipsoid; the generator ([`waypoints::WaypointPath::plan_over`])
resolves it against a [`follow::Ground`] the caller hands in (a closure from
longitude and latitude, in degrees, to metres over the ellipsoid, or `None`
where it knows nothing). The camera flies an envelope of the ground ahead,
not a copy of it: see [`follow`] for what it guarantees (it clears the
highest ground of the next `lead_s` seconds, and is continuous in position
and velocity). Every value that shapes it is the caller's. Over a ground, the stated speeds are ground speeds, over the path as flown at sea level.

```
use tuile_tape::follow::Follow;
use tuile_tape::waypoints::{Length, Waypoint, WaypointPath};

let path = WaypointPath {
    waypoints: vec![
        Waypoint::parse("0.5,42.7,agl=120:90,-5:0")?,
        Waypoint::parse("0.6,42.7,agl=120:90,-5:60")?,
        Waypoint::parse("0.7,42.7,agl=120:90,-5:0")?,
    ],
    length: Length::Natural,
    fps: 30.0,
    fovy_deg: 60.0,
    start_utc: None,
};
let follow = Follow { lead_s: 6.0, smooth_s: 4.0, clearance_m: 30.0, sample_s: None };
// The caller's ground: here, a plain at 800 m.
let cameras = path.cameras_over(&|_lon: f64, _lat: f64| Some(800.0), &follow)?;
assert!(cameras.len() > 2);
# Ok::<(), String>(())
```

The command line builds the ground from a quantized-mesh terrain:

```bash
cargo run -p tuile-tape --bin tuile-tape -- path flight.mcap natural 30 60 none \
    --terrain-url <layer.json> --terrain-level 12 \
    --lead-s 6 --smooth-s 4 --clearance-m 30 \
    0.0,42.7,agl=120:90,-5:0 0.1,42.7,agl=120:90,-5:70 0.2,42.7,agl=120:90,-5:0
```

## Playing a tape on the wall clock

A tape's frames are indexed, not timed: the camera messages' log time is the
frame index over sixty whatever rate the generator used, and `/clock` states
the sky's instant, not the wall's. A tape may therefore state how long a frame
lasts ([`Tape::set_pace`]): an exact rational number of seconds in one MCAP
metadata record ([`pace::PACE_RECORD`]), which every reader that streams
messages passes over and which a tape that does not state it does not carry.
[`Tape::pose_at`] then gives the camera at a time, interpolated (position and
field of view linearly, the look by a rotation that stays normalised and
continuous), and says when the tape is over. The period is the tape's own
when it states one, else the caller's; a tape with neither is refused, never
guessed at.

## A film from a tape

[`film::cameras`] gives the cameras of a film of so many pictures a second. A
recorded session states the wall instant of each frame (`/viewer/frame`), at
a display's uneven pace: its cameras are resampled by those instants, so that
the film plays at the speed flown. A tape that states none was written frame
by frame, and is one picture a camera, to the bit. The camera messages' log
time decides nothing: it is the frame index in both.

## Where it sits

Depends on `tuile-core` and `tuile-camera`. Used by `tuile-viewer` (record and
replay), `tuile-bake` and `tuile-film-native` (camera paths), `tuile-record`
(a recorded session read), and outside this repository by `tuile-usd`
([tuile-openusd](https://github.com/lapoule-dev/tuile-openusd): a tape as a USD stage).

## Command-line tools

Both read a trace written by the viewer.

`tuile-scan-black` measures, for each picture, how much of the ground is bare,
and prints the worst frames with their timestamps.

```bash
cargo run --release -p tuile-tape --bin tuile-scan-black -- trace.mcap
```

`tuile-trace-dump` writes the rendered frames out as PNG files, one every
`every-n` (default 1).

```bash
cargo run -p tuile-tape --bin tuile-trace-dump -- trace.mcap out-prefix [every-n]
```

Neither takes flags: arguments are positional.

## Features

None.

## Documentation

- [`docs/01-architecture.md`](https://github.com/lapoule-dev/tuile/blob/main/docs/01-architecture.md)
