<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# tuile-viewer

The interactive globe viewer, as a library — on a desktop, a phone and in a
browser.

A winit window driving the logical geometry server in **progressive** mode:
the server (terrain × imagery) runs off the window's thread — on a tokio
runtime on a desktop and a phone, in a Web Worker in a browser — and the
window sends the camera every frame and pumps decoded tiles to the GPU as
they arrive, refining as you orbit and zoom.

# One application, two shells

The application itself — the `app` module's frame step, gestures, loading
indicator, lifecycle, steering — is shared by every target, and so are its
renderer (`tuile-wgpu`), its controls (`tuile-ui`) and its camera
(`tuile-camera`). What differs is the *shell* around it: where the session
is brought up and what it is made of. The desktop and the phone are the
`native` shell; the browser is the `web` shell, a WebGPU or WebGL2 canvas
with the geometry server in a worker, exported as an ES module. Both hand
the application the same session handles under the same names, so no line
of the application asks which one it runs in. See
`docs/explorations/web-native-convergence.md`.

Everything a person sees is here — the window, the camera and its controls,
the start flags, the steering URLs, the scripting dictionary, the journal —
and none of it knows where the ground comes from. A binary is a
[`ViewerHost`]: who the application is, which layers it offers, and a
[`Sources`] to fetch them through. See [`embed`] for the three answers and
an example, and `docs/16-embedding-the-viewer.md` for the walk-through;
`examples/wgpu-viewer` is the host that answers with the public connectors.

Drag: orbit. Right-drag: pan. Wheel: zoom. W: wireframe. F: freeze. Esc: quit.
N, or a click on the compass ring: north up, about the point at the centre
of the view. L: centre on the current location, at the present altitude.
S (or *View › Save Snapshot*, or `tuile://snapshot`): the picture drawn —
the globe without the controls — saved as a JPEG whose EXIF carries the
eye's position and height, the heading, the time and, in its user comment,
the whole view as JSON (`src/photo.rs`); into `~/Pictures/Tuile` on a
desktop, as a download on a page. `[snapshot]` of the configuration file
sets the folder, the format (`jpeg` at quality 95, or a lossless `png`) and
the layers drawn over the globe (`shapes`, `hud`, `controls`).

The session opens straight down on France from 2 000 km. These flags move
that, and are the only flags there are (`--help` lists them with the keys):

```text
--lon <deg> --lat <deg>   where the eye is, east and north positive
--altitude <m>            its height above the ellipsoid, 1 to 1e8
--heading <deg>           where it looks, 0 = north, clockwise
--pitch <deg>             how far below the horizon, 90 = straight down
--here                    over the current location, instead of --lon/--lat
--time <when>             the instant the scene is lit for: now, sunset,
                          sunrise (the next one over the start view), or
                          RFC 3339 (2026-06-21T19:42:00Z)
--time-offset <d>         added to it: -30m, -3h30m, 45m, 90s
--time-rate <x>           scene seconds a second: 1, 30, 0 (frozen), -1
--max-altitude <m>        the highest the eye may go, above the ellipsoid;
                          36 043 km by default (twice the distance at which
                          the globe fits the view)
```

The eye is held between a floor, a metre over the ground, and a ceiling,
`--max-altitude` above the ellipsoid — every gesture, a link, `--altitude`,
the control API and a host's `place` alike; only a host's `drive` is its own.
Past either bound it is brought back without a word, and a zoom out slows
into the ceiling rather than stopping against it. A host sets both per frame
through `HostCamera::set_min_altitude` and `set_max_altitude`, or on the
`CameraController` it hands the viewer.


`--scene <file>` opens a scene document (`.yaml`, `.yml` or `.json`, the
scene language of `tuile-scene`): the eye of its camera, its date and pace,
its air and look, its relief, its imagery layer and its 3D Tiles, each
handed to what the flags and the configuration file already fill — a flag
wins over the scene, the scene over the file. A window, the terminal
(`tuile --scene`) and a headless run (`control::Start::scene`) read it
through one entry, `tuile_viewer::scene::open`. What this viewer cannot
draw yet (a Sun set by hand — which a film does place — an author's body, an air that changes with
time, a second imagery layer, a tileset by address…) is refused with the
node that says it; nothing is dropped in silence. `scenes/valley.yaml` is
an example, its addresses example hosts.

C copies a link to the present view and its moment. A running viewer can be
steered by other programs with URLs of the same form — `tuile://goto?…`,
`north`, `here`, `view?…`: see `steer` for the vocabulary and what it cannot
do.

A `goto` takes the clock's three flags as `time=`, `timeOffset=` and
`timeRate=`, read by the same parser as the flags and a page's options. A
`sunset` or a `sunrise` is the next one *where the link leads*, not where the
eye was; without `time=` the clock is left as it is. Half an hour before
sunset at the Pic du Midi, an hour of the scene every two minutes:

```text
open "tuile://goto?lon=0.1418&lat=42.9365&altitude=3100&heading=290&pitch=0&time=sunset&timeOffset=-30m&timeRate=30"
```

The link C copies carries the clock the same way: counted from the nearest
sunset or sunrise when the clock was started from one
(`time=sunset&timeOffset=-12m`), so it brings back that moment of the evening
on whatever day it is opened; as an RFC 3339 instant otherwise; with
`timeRate=` when the clock does not run in real time. The
application bundle (`macos/README.md`) registers the scheme and carries a
scripting dictionary, through which a script reads the view — position,
attitude, target, range, tile counts: see `snapshot` — and commands it.

The current location comes from the operating system's location service
(macOS, cargo feature `current-location`, on by default), which asks the
person before it answers; elsewhere `--here` and L say it is not available
and change nothing. The coordinates are never logged or written anywhere.

`--record path.mcap` (or `TUILE_RECORD`, or `O` / View > Record Session)
records the session: each frame's camera, wall and scene clocks, viewport,
render origin, atmosphere and input, and the pictures drawn — read back from
the GPU through a ring of staging buffers, never waiting for one, and
encoded on threads of their own (`--record-fps`, `--record-scale`,
`--record-codec`). `--replay path.mcap` flies a camera path on the wall clock:
the pose shown is the tape's at the elapsed time, interpolated, so the flight
lasts what the tape says whatever the refresh does (the period is the tape's
own, or `--replay-period 1/24` for a tape that states none), and with
`--record` the flight is recorded as a session with its pictures.
`TUILE_REPLAY=path.mcap` flies the camera path again, one pose a drawn frame
unless the tape states its period; the control API's `Headless::replay` draws any recorded frame
again, at its own clocks. The format lives in `tuile-tape`
(`tuile_tape::session`); `tuile-record` makes a film, a Parquet sidecar, plots
and a diagnosis of a recording. `TUILE_STEER_SCRIPT=<file>` plays steering
URLs on a timeline (`<seconds> <tuile://…>` or `<seconds> quit`), for a
session that can be recorded again.

## Telemetry

The viewer can send its performance numbers while it runs — frame time and
interval percentiles, uploads per frame, the graphics budget's signals, tile
requests by where they were answered and, on a desktop, sampled CPU profiles
— to a collector of the host's choosing, over OTLP/HTTP (and to Pyroscope
for the profiles). **Nothing is sent unless an endpoint is configured**, and
the menu's *Telemetry* items (`tuile://telemetry?metrics=off&profiling=on`)
switch each part off and on while it runs.

| platform | configuration |
|---|---|
| desktop | `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_METRIC_EXPORT_INTERVAL`, `TUILE_PROFILING_ENDPOINT`, `TUILE_PROFILING`, `TUILE_PROFILING_HZ`, `TUILE_TELEMETRY_LOG_TARGETS`; else the configuration file's `[telemetry]` |
| phone | the configuration file's `[telemetry]` (no profiles: the platform has no sampler) |
| page | `createViewer(…, { telemetry: { endpoint, headers, attributes, intervalSeconds } })` (no profiles; the browser's own request timings instead) |
| Bevy | `TuilePlugin::with_telemetry(TelemetryConfig { … })` |

What is sent is the program, its version and commit, the OS, the device
class, the GPU, a random identifier drawn at each launch, and the numbers
themselves, among them the per-level counts (`tuile_by_level{series, level}`,
`drawn` the tiles the frame actually drew) and the budget's bytes per level
(`tuile_budget_bytes_by_level{class, state, level}`). **When telemetry is on,
the camera's pose — position, height, orientation, field of view — is
sent** (`tuile_camera_*`, sampled once a second from the camera between the
eyes, its altitude the one the status readout shows); **nothing about the
device's location**: what *centre on my location* asks the system for moves
the camera and goes nowhere else — though a camera moved there is then where
the device is, and its pose says so. **Never** a tile's identity or address,
a source's URL, or anything about the person: the resource
attributes and the metric labels go through allow-lists where they leave
(`tuile_telemetry::resource`). A token is a header — never part of a URL,
never logged — kept in the system's secure storage when a configuration file
brings it. A web page's token is visible to whoever reads the page: it must
be a push-only one the collector limits by origin and rate.

On a desktop or a phone, `TUILE_TELEMETRY_LOG_TARGETS=tuile_budget=debug`
also sends the `tracing` events of the targets it names as log records, whatever
`RUST_LOG` says for the console (`tuile_telemetry::bridge`): naming a target is
the statement that its fields are fit to leave the machine. A page sends none.

With the `control` feature — tests and debug builds only — `control` runs
the same application headless, steps it frame by frame and reads it back:
see that module.

## Where it sits

Depends on `tuile-wgpu`, `tuile-ui`, `tuile-camera`, `tuile-planetary`,
`tuile-terrain`, `tuile-atmosphere`, `tuile-overlay`, `tuile-tape` and
`tuile-core`; natively on `tuile-native-fetchers`, `tuile-storage-foyer`,
`tuile-metrics` and `tuile-cesium-ion`, in a browser on `tuile-web`; on
`tuile-telemetry` everywhere. Its hosts
are `examples/wgpu-viewer` (desktop, phone), the `@lapoule-dev/tuile-viewer`
package (browser) and any application that embeds it. The example of a host
is in [`embed`].

## Features

- `current-location` *(default)* — the operating system's location service
  on macOS and iOS, for `--here` and L.
- `application` *(default)* — what makes the viewer an application:
  steering URLs, a message window, the clipboard; on a phone, the device's
  memory and temperature. macOS and iOS; elsewhere it compiles to nothing.
- `control` — the viewer headless, driven frame by frame over a localhost
  socket. Tests and debug builds only; refused in an iOS release build.

## Documentation

- [`docs/16-embedding-the-viewer.md`](https://github.com/lapoule-dev/tuile/blob/main/docs/16-embedding-the-viewer.md)
- [`docs/11-crate-wgpu.md`](https://github.com/lapoule-dev/tuile/blob/main/docs/11-crate-wgpu.md)
