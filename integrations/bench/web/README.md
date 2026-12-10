# Flight bench: the comparison page

A static page that sets two runs of one scenario side by side, frame-accurately:
top = before, middle = the difference, bottom = new, with each run's anomaly
strips along tape time. The contract it reads is `docs/23-flight-bench.md`
(sections 3.2 to 3.4, 3.7 and 6).

Astro (static output, `dist/`) and strict TypeScript, no UI framework: the page
is one static document (`src/pages/index.astro`) and modules under `src/lib/`
that run in the browser. Two runtime dependencies, `@mcap/core` (the MCAP
indexed reader) and `fzstd` (zstd, the one chunk compression the engine's
writer uses); versions pinned exactly, lockfile committed.

## Run it

```sh
npm ci
npm run check            # astro check: the types of the page, the tests and the sample generator
npm test                 # vitest: no browser, no network
npm run build            # the static page into dist/ (what the edge worker serves)
npm run samples          # a synthetic store in ./sample-store (needs Chrome; see below)
npm run serve            # build, then http://127.0.0.1:8099/  (node serve.mjs [store-root] [--port N])
npm run dev              # astro dev, the store read from $BENCH_STORE (default ./sample-store)
```

The page reads a store through two requests only:

| Request | Answer |
|---|---|
| `GET <store>/_list?prefix=<key prefix>` | `{ "prefix", "prefixes": ["<prefix>a/", ...], "objects": [{ "key", "size" }] }`, one level, `/` as the delimiter |
| `GET\|HEAD <store>/<key>` | the object, with `Range` support (206) |

`<store>` is `/store` on the page's own origin (`?store=/path` picks another
path of the same origin). The development server and `astro dev` answer both
from a directory; the edge worker (`worker/`, see its README) answers both from
the bucket. The specification has no index file: the page lists by prefix.

The address bar carries the selection and the instant:
`?s=<scenario>&d=<digest>&b=<version>/<run>&n=<version>/<run>&t=<tape s>&g=<gain>`.

## What the page reads per run

One file, `runs/<scenario>/<digest>/<version>/<run>/session.mcap`
(docs/23-flight-bench.md, sections 3.2 to 3.4 and 3.7), **by HTTP byte
ranges, never downloaded whole**: a `HEAD` for its size, then the MCAP indexed
reader (`McapIndexedReader` over `src/lib/range.ts`) asks for the footer, the
summary section and only the chunks holding the messages it wants. A store
that answers a range request with anything but 206 is refused, never sliced.

| What | Where in `session.mcap` | Module |
|---|---|---|
| finished or not | the last 37 bytes (footer and closing magic), then the summary section, whose metadata index must name `tuile.bench.manifest`: two ranged reads | `finished.ts` |
| the manifest (scenario, GPU class, picture size, validity, `capture.gop`) | metadata record `tuile.bench.manifest`: `schema` `"1"`, `json` one object | `manifest.ts` |
| the summary (the five figures, `detector_order`) | metadata record `tuile.bench.summary`, of the same form | `summary.ts` |
| the drawn frames: step, tape instant, pace | `/viewer/pace`, one message per drawn frame | `session.ts` |
| each drawn frame's wall instant | `/viewer/frame` of the frame's step (joined by the step's stamp, `step × 1/60 s`) | `session.ts` |
| the anomaly strips | `/anomalies` (`tuile.Anomaly`): one row per drawn frame per detector | `anomalies.ts` |
| segments, ground speed, height above ground | `/flight/segments` and `/flight/frame`, keyed by tape frame, joined through `/viewer/pace` `tape_s` | `flight.ts` |
| the pictures | `/video` (`foxglove.CompressedVideo`, H.264 Annex B, sequence = drawn frame) | `video.ts` |

A metadata record of a `schema` the page does not know is refused; a topic
message whose `version` is not 1 is refused, naming it; unknown keys, fields
and detectors are ignored. A session without `/viewer/pace` or `/viewer/frame`
is refused with a message naming the missing topic. A session without
`/anomalies` (not checked yet) is shown without strips, under a notice; one
without the flight topics, without segments and tracks, under a notice.

The strips: holes from the `holes` rows (the three hole detectors together, a
pixel counted once), download delay from the `download_delay` rows
(`magnitude` in s, `null` when nothing waits; `events` = tiles waiting, shown
on hover), flicker, textures change and vertices change from their own rows,
each strip the rows' `fraction` per drawn frame.

The aux planes (`/aux/*`) and every other topic of the session are not read.

## The page

- **Frame accuracy.** Drawn frame *n* is `/video` message of sequence *n*.
  The page reads, through the file's message index, the messages from the key
  frame at or before *n* (`capture.gop × ⌊n / capture.gop⌋`, or a later one
  after a gap in the capture, told by its IDR slice) to *n*, feeds them to the
  browser's WebCodecs `VideoDecoder` and shows the last decoded frame; stepping
  forward within a group feeds only the next messages. The codec string comes
  from the first key frame's SPS. No `<video>` element. Only the chunks holding
  those messages are fetched.
- **Alignment.** By tape instant (`src/lib/align.ts`, pure, tested): each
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
- **Figures.** Each run's summary figures (holes, download delay p95,
  flicker, textures, vertices, with their units) sit under the strips' names.
- **Repetitions** (`R`). For the scenario and the two versions selected: the
  valid runs of each, each figure as its median and its spread (min to max),
  and "differs" only when the two ranges do not overlap (specification, section
  6). An invalid run is listed with its reasons, never dropped. With fewer than
  three valid runs on a side, or runs from more than one GPU class, the figures
  are not compared and the page says why. `src/lib/figures.ts`, pure, tested.
  It reads each run's manifest and summary records only, not its topics.
- **One picture alone.** Beside the stack (the default), `1`, `2`, `3` show
  Before, the difference or New alone, filling the picture area (at 1920x1080
  the whole picture is about 2.6 times larger than in the stack); `4` or `S`
  go back to the stack. In a single picture `B` flips Before and New in place at
  full size. The arrangement is in the link (`a=before|diff|next`); zoom, pan,
  the pixel readout and the count work the same in both.
- **Segments and tracks.** When a run's session carries its flight
  (`/flight/segments`, `/flight/frame`), each side shows a row naming the scenario's
  segments (path, hold, zoom, orbit) above its strips, with the boundaries drawn
  across every strip and track, and two thin tracks under the strips (ground speed,
  height above ground) on the same time axis, each with its unit and its range.
  A session without them loads; those rows are absent.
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
message, no pictures. Checked in headless Chrome (macOS) on the sample store:
decoded frames carry their own index (the counter below), in order and out of
order, across key frames. The layout is made for a laptop screen (three pictures
fit a 1280x640 window without scrolling); below 860 px wide it stacks and
scrolls.

## The sample store

`npm run samples` writes a store laid out as section 3.2: one scenario, runs
of three engine versions (one on another GPU, to see the banner): three valid
repetitions of one version, an invalid one and three valid ones of the next
(summary figures vary a little per repetition; the download delay is made equal
on both sides, so that figure does not differ), and two unfinished runs (one
without the manifest record, one cut short with no footer). Each run is one
`session.mcap` written with the MCAP library's own writer, zstd chunks
(`samples/session-writer.ts`): `/viewer/pace`, `/viewer/frame`, `/video`,
`/anomalies`, `/flight/segments`, `/flight/frame`, and the summary and
manifest records. The pictures are synthetic shapes
(see `samples/scene.js`): before has a hole (3.0 to 4.2 s) and a late drape
(7.0 to 7.6 s); new has a flicker (6.0 to 6.5 s), a coarse patch (1.0 to
1.4 s), and a 0.5 s stall (8.0 s), and draws the moving probe 6 px lower;
the two runs draw 300 and 228 frames.

The sample store is generated on demand and not committed. The pictures are
encoded by the browser's own H.264 encoder in a headless Chrome
(`samples/encode.html`, Annex B, a key frame every 30 frames); no ffmpeg.
`CHROME=/path/to/chromium npm run samples` picks the browser. A frame counter is
drawn into each picture (top left) so a decoded frame can be checked against
its index. The tests write their own small sessions with the same writer
(`test/sessions.ts`), with H.264-shaped access units in place of pictures.
