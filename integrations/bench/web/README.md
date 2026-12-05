# Flight bench: the comparison page

A static page that sets two runs of one scenario side by side, frame-accurately:
top = before, middle = the difference, bottom = new, with each run's anomaly
strips along tape time. The contract it reads is `docs/23-flight-bench.md`
(sections 3.2, 3.3, 3.7 and 6).

No build step: plain ES modules, JSDoc, the browser's own APIs. One runtime
dependency (`mp4box`, a demuxer), one development dependency (`mp4-muxer`, used
only by the sample generator), both pinned, lockfile committed. `mp4-muxer` is deprecated upstream (superseded by `mediabunny`, MPL-2.0); it is used only to regenerate the sample runs, never by the page, and `mediabunny` would replace it if it stops working.

## Run it

```sh
npm ci
npm run samples          # a synthetic store in ./sample-store (needs Chrome; see below)
npm run serve            # http://127.0.0.1:8099/  (node serve.mjs [store-root] [--port N])
npm test                 # node --test: no browser, no network
```

The page reads a store through two requests only:

| Request | Answer |
|---|---|
| `GET <store>/_list?prefix=<key prefix>` | `{ "prefix", "prefixes": ["<prefix>a/", ...], "objects": [{ "key", "size" }] }`, one level, `/` as the delimiter |
| `GET <store>/<key>` | the object, with `Range` support (206) |

`<store>` is `/store` on the page's own origin (`?store=/path` picks another
path of the same origin). The development server answers both from a
directory; the edge worker (`worker/`, see its README) answers both from the
bucket. The specification has no index file: the page lists by prefix and
ignores a run directory without `manifest.json`.

The address bar carries the selection and the instant:
`?s=<scenario>&d=<digest>&b=<version>/<run>&n=<version>/<run>&t=<tape s>&g=<gain>`.

## What the page reads per run

`manifest.json` (finished-run marker, GPU class, picture size, validity),
`summary.json` (read, not yet shown), `frames.mp4`, and `timeline.json`.

The specification stores per-frame anomalies as Parquet for notebooks; a
browser should not need a Parquet reader. `timeline.json` is the same data as
one small JSON file, with the specification's column names and units, written
by the checker beside `anomalies.parquet`:

```text
{
  "schema": 1,
  "run": "<run-id>",
  "scenario": { "name", "digest" },
  "engine_version": "<engine-version>",
  "valid": bool,                     // manifest validity.valid
  "reasons": [string],               // manifest validity.reasons
  "pace": "wall",
  "wall_period_s": number,
  "segments": [{ "kind": "path" | "hold" | "zoom" | "orbit", "start_s": number, "end_s": number }],  // optional
  "ground_speed_mps": [number],      // optional, one per frame
  "agl_m": [number],                 // optional, one per frame
  "tape_period": "1/30" | null,      // the tape's own pace as an exact rational, when it states one
  "detector_order": ["holes", "download_delay", "flicker", "texture_change", "vertex_change"],
                                     // the strips, in the owner's order; ids the page does not know are ignored
  "frames": N,                       // drawn frames; every array below has N entries
  "tape_s":  [number],               // per frame, from /viewer/pace; ascending
  "wall_s":  [number],               // seconds since the first drawn frame
  "frame_s": [number],               // wall duration: until the next drawn frame
  "detectors": {                     // the six detectors of section 5, all present
    "hole_missing" | "hole_coarse" | "hole_texture_late" | "flicker" | "texture_change" | "vertex_change": {
      "pixels":    [integer],        // anomalies.parquet columns, rows with zero pixels included
      "fraction":  [number],
      "magnitude": [number | null],
      "events":    [integer]
    }
  },
  "holes_fraction":   [number],      // the three hole detectors together, a pixel counted once
  "download_delay_s": [number],      // see below
  "download_waiting": [integer]      // how many such tiles are waiting at this frame (shown on hover)
}
```

Frame *n* of the arrays is sample *n* of `frames.mp4`. Unknown keys are ignored; a `schema` the page does not know is refused with a message. Two series are not
columns of `anomalies.parquet`, and are for the checker to define:

- `holes_fraction`: the union of the three hole detectors (the specification
  counts a pixel once in the holes figure); the page cannot make the union from
  the three fractions.
- `download_delay_s`: download delay is a per-tile figure in the specification
  (section 3.7), not per frame. For a strip along time the page needs one value
  per frame: the longest wait, at this frame, of a tile wanted by the present
  view that has not yet been drawn `exact` (`frame wall time - wanted_us`, over
  the `lifecycle.parquet` rows whose `present_first` is true), `0` when none
  waits.

## The page

- **Frame accuracy.** `frames.mp4` is demuxed with `mp4box` from its `moov`
  box (fetched alone, by range) and decoded with the browser's WebCodecs
  `VideoDecoder`, a group of pictures at a time, from its key frame. No
  `<video>` element. It needs the bench's mp4: H.264, no B-frames (refused
  otherwise), key frame first.
- **Alignment.** By tape instant (`public/src/align.js`, pure, tested): each
  side shows its last frame drawn at or before the instant. When that frame
  has been on screen longer than 2.5 times the run's median frame duration (a
  stall, or the end of the run), the side shows "no frame at this instant".
- **Difference.** A WebGL2 fragment shader on the two decoded frames:
  `d = max over channels of |before - new|`, shown through a colour ramp.
  The gain (1x to 255x, logarithmic) is a control and the scale is written
  beside it ("full scale = N of 255 code values"). "Mark every non-zero
  difference" keeps any difference of at least one code value visible whatever
  the gain.
- **Strips.** Holes, download delay, flicker, textures change, vertices
  change, for each run, over one shared tape axis. A strip's colour is a
  square-root scale of the value over the larger of the two runs' maxima, with
  a floor so a small value stays visible. A run the bench declared invalid
  gets a red banner, a red badge and hatched strips. Click or drag a strip to
  seek; the white line is the instant. Next/previous anomaly jumps to the start
  of the next flagged episode on either side (a download delay counts above
  0.25 s, a page choice).
- **What is not shown.** Two runs of different scenario digests (different
  flights) or picture sizes (no difference picture) are not shown.
  Runs from different GPU classes are shown, under a loud banner: the
  difference picture then mixes hardware with engine changes and the anomaly
  figures are not comparable. Specification section 6 says the page refuses
  them ("The page refuses to set two runs against each other otherwise"); the
  owner decided on the banner, and the specification is to be corrected.
  Any comparison of figures (medians, spread) stays off in that case; the page
  has no such view yet.

- **Zoom and pan.** One view for the three pictures: the wheel zooms about the
  pointer, a drag pans, double-click or `0` shows the whole picture again, up to
  64 screen pixels per source pixel (past 1:1 at once). Magnified, the pictures
  are sampled nearest-neighbour: a pixel is a pixel. The zoom is read in the
  footer. The pictures' share of the width is a slider in the header (`p=` in the
  link, with `z`, `x`, `y` for the view). Three 16:9 pictures stacked and all
  visible cap the whole-picture view at a third of the window's height (about
  215 px tall at 1280x720, 330 at 1920x1080): the larger share of the width pays
  off when zoomed.
- **Under the pointer.** The pixel's position and its value in Before and New and
  their difference per channel, in code values, read from the source pixels.
- **Count.** Beside the difference picture: how many source pixels differ at this
  frame and the largest difference in code values, computed exactly on the GPU
  from the source pixels (not from the display). "Count from N code values"
  sets the smallest difference counted; the lossy video's own noise is mostly 1.
- **Blink.** `B` (or the button) flips the top picture between Before and New in
  place, its chip says which.
- **Figures.** Each run's `summary.json` figures (holes, download delay p95,
  flicker, textures, vertices, with their units) sit under the strips' names.
- **Repetitions** (`R`). For the scenario and the two versions selected: the
  valid runs of each, each figure as its median and its spread (min to max),
  and "differs" only when the two ranges do not overlap (specification, section
  6). An invalid run is listed with its reasons, never dropped. With fewer than
  three valid runs on a side, or runs from more than one GPU class, the figures
  are not compared and the page says why. `public/src/figures.js`, pure, tested.
- **One picture alone.** Beside the stack (the default), `1`, `2`, `3` show
  Before, the difference or New alone, filling the picture area (at 1920x1080
  the whole picture is about 2.6 times larger than in the stack); `4` or `S`
  go back to the stack. In a single picture `B` flips Before and New in place at
  full size. The arrangement is in the link (`a=before|diff|next`); zoom, pan,
  the pixel readout and the count work the same in both.
- **Segments and tracks.** When a run's `timeline.json` has `segments`,
  `ground_speed_mps` and `agl_m`, each side shows a row naming the scenario's
  segments (path, hold, zoom, orbit) above its strips, with the boundaries drawn
  across every strip and track, and two thin tracks under the strips (ground speed,
  height above ground) on the same time axis, each with its unit and its range.
  A timeline without them (older runs) loads; those rows are absent.
- **Legend** (`L`): what the orange shades, the grey dashes, the white line, the
  red hatching and the difference colours mean.

Keys: Space play/pause, Left/Right step New one frame, Shift+Left/Right step
Before, A / Shift+A next / previous anomaly, wheel zoom, drag pan, 0 whole
picture, B blink, R repetitions, L legend, Esc close.

## Browsers

Needs WebCodecs `VideoDecoder`, WebGL2 and an H.264 decoder. Tried: Chrome
(macOS), headless. Not tried: Safari (WebCodecs since 16.4; whether a
`VideoFrame` uploads to a WebGL2 texture there is unverified), Firefox,
Chromium on Linux. A browser without `VideoDecoder` shows the strips and a
message, no pictures. The layout is made for a laptop screen (three pictures
fit a 1280x640 window without scrolling); below 860 px wide it stacks and
scrolls.

## The sample store

`npm run samples` writes a store laid out as section 3.2: one scenario, runs
of three engine versions (one on another GPU, to see the banner): three valid
repetitions of one version, an invalid one and three valid ones of the next
(summary figures vary a little per repetition; the download delay is made equal
on both sides, so that figure does not differ), and an unfinished run (no
manifest). The pictures are synthetic shapes
(see `samples/scene.js`): before has a hole (3.0 to 4.2 s) and a late drape
(7.0 to 7.6 s); new has a flicker (6.0 to 6.5 s), a coarse patch (1.0 to
1.4 s), and a 0.5 s stall (8.0 s), and draws the moving probe 6 px lower;
the two runs draw 300 and 228 frames.

The sample store is generated on demand and not committed; only the 46 kB
clip `test/fixtures/frames-61.mp4` is. The mp4 files are encoded by the browser's own H.264 encoder in a headless
Chrome (`samples/encode.html`) and muxed by the pinned `mp4-muxer`; no
ffmpeg. `CHROME=/path/to/chromium npm run samples` picks the browser. A frame
counter is drawn into each picture (top left) so a decoded frame can be checked
against its index. `node samples/make-samples.mjs --fixture` rewrites the
61-frame clip the demuxer test reads.
