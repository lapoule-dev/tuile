# Compositing at the join

*Exploration, 2026-11-14; ported onto the host's join on 2026-12-02.*

## Why

A host that lays pictures over parts of a film (stills, short clips) used
to do it after delivery: download the delivered file, decode all of it,
lay each picture over its range, encode all of it again. That is a second
lossy generation over every frame, and a whole-film decode and encode for
a few seconds of pictures.

The decision (Laurent, 2026-11-14):

- the pictures are laid over the **uncompressed** film (the mezzanine),
  where the segments are joined, never in the render nor in the
  compression;
- the compression stays purely technical and knows nothing of pictures;
- the mezzanine gets **key frames** where the pictures start and end, so
  that the film can be cut there without decoding.

## What tuile knows, and what it does not

tuile knows one generic thing: **a layer laid over a range of a
mezzanine**. A range of film frames, a layer (a still or a clip, by its key
in the run store), an opacity ramp at either end, a slow zoom, and how
many views the picture packs side by side. Nothing in tuile is called a
photo, a pause or a media; tuile does not decide which ranges get a layer,
and it does not cut the film to put the result in. The host prepares its
pictures (orientation, crop, upload to the run store), decides the ranges,
and joins the film.

## The pipeline

```text
render segments (mezzanine; IDR forced on SegmentOrder::key_frames = each range's first frame and the one after its last)
   │
   ├─► composite, one per range, each as soon as the segments that hold it are in  (Service::composite, POST /composite)
   │     fetch the range only (assemble::fetch_range) ─► decode it ─► lay the still or the clip
   │     ─► encode it with the render's own encoder (setup::film_sink) ─► one piece, IDR to IDR,
   │        beside the segments in their store
   │
   └─► the host's join (assemble::Join, through Service::compress_joined_by / assemble::gather_joined):
         the segments cut on those IDRs, each piece in its range's place (concat::join_pieces),
         sample copy ─► the film checked (every frame the receipts add up to, at its cadence) ─► compress
```

The compression decodes the joined film either way, so there is one lossy
generation for the whole film plus one, near-transparent, for the frames
under a picture.

## What this rests on

Already in `main` (#231, "a render's segments joined by the host"):

- **Key frames where asked.** `SegmentOrder::key_frames` names film frames
  on which the encoder forces an IDR beside the GOP's (`encode::Frame::key`:
  `NV_ENC_PIC_FLAG_FORCEIDR` on NVENC, `ForceKeyFrame` on VideoToolbox;
  `setup::film_sink_with_keys`). An encoder that cannot force them (AV1 in
  software, a spatial film) refuses a film that asks for any.
- **Pieces joined.** `tuile_mp4::film::join_pieces` joins runs of samples,
  each a whole film or cut on a sync sample, refusing a piece that does
  not start on one; `tuile_farm::concat::join_pieces` is it with the farm's
  errors.
- **The join is the host's.** `assemble::gather_joined` hands the render's
  segments, fetched and in film order with their first frame, to the
  host's `Join`, and checks the film it writes as `gather` does.
  `Service::compress_joined_by` is the final stage over it, `Service::card`
  lets the host's own work wait its turn with the renders, and
  `Service::store` names where the segments are.

And the mezzanine itself (`Profile::mezzanine`): HEVC Main10, no B-frames,
no lookahead, an IDR a second. Every IDR is a clean cut.

The join refuses pieces whose stream descriptions differ. A piece must
therefore come out of the **same encoder settings** as the render's
segments: it is encoded through the render's own sink (`setup::film_sink`)
with the render's codec and bitrate, which the order carries.

## What this change adds

1. **`tuile_mp4::film::Track`**: `range` (the track cut down to a run of
   its samples, each where it is in the file; a run starting on a sync
   sample decodes on its own) and `rotation` (the track header's matrix as
   degrees clockwise: a phone held upright writes 90).
2. **`tuile_farm::assemble::fetch_range`**: the segments that hold frames
   `first..=last`, and only those, each with the run of its samples that
   are those frames, the first starting on a key frame or the fetch
   refused, the frame named. Only the receipts of the tasks that hold the
   range need be in: a range is taken while the rest of the film is still
   rendering.
3. **`tuile_farm::composite`**, the contract:
   - `CompositeOrder { run, render_id, segments, fps, first, last, layer,
     fade_seconds, zoom, views, codec, mbps, out }`; `key_frames()` gives
     the two frames the render is to be asked for (`first`, `last + 1`);
   - `Layer::Still { key }` | `Layer::Clip { key }`, run-store keys;
   - `CompositeDone { key, frames, bytes, fetch_seconds,
     composite_seconds }`;
   - `opacity` (the fade: the film's own picture on the range's first and
     last frames, opaque between, a fade at most a quarter of the range)
     and `zoom_at` (linear over the range).
4. **`tuile_film_native::decode`**: a run of samples decoded by the
   machine's decoder (NVDEC with `nvenc`, VideoToolbox with
   `videotoolbox`) into 8-bit I420, ten-bit streams dithered down by the
   compression's `p016_to_nv12`.
5. **`tuile_film_native::composite`**: each picture of the range with the
   layer laid over in BT.709 limited-range Y'CbCr: cover, centred, zoomed,
   faded, in each view; a clip turned upright by its track header and
   resampled to the film's cadence, its last picture held; then the
   render's own sink. The piece holds exactly the range's frames, or the
   composite fails.
6. **`Service::composite` and `POST /composite`**: the range fetched from
   where the segments are kept, the layer from the run store, the card
   waited for with the renders, the piece put beside the segments under
   `out`. Traced as a `composite` span (`fetch`, `card_wait`,
   `composite_frames`, `upload` inside).

## How a host uses it

1. Before rendering, it knows its ranges. Each segment order carries
   `key_frames`: every range's `CompositeOrder::key_frames()`.
2. Once the segments that hold a range are in, it posts the range's
   `CompositeOrder` to `/composite` (or calls `Service::composite`). Ranges
   are independent: they run in parallel, each waiting for the card.
3. For the final stage it fetches the pieces (`Service::store`) and calls
   `Service::compress_joined_by` with a `Join` that cuts the segments on the
   key frames and puts each piece in its range's place:

   ```rust
   // Segments of frames 1..=40 and 41..=75; a piece for frames 21..=50.
   Box::new(move |segments, _first, film| {
       join_pieces(
           &[
               Piece::cut(&segments[0], 0..20),  // frames 1..=20
               Piece::whole(&piece),             // frames 21..=50
               Piece::cut(&segments[1], 10..35), // frames 51..=75
           ],
           film,
           true,
       )
   })
   ```

   The gather then checks that the film carries every frame the receipts
   add up to, at its cadence: a piece of the wrong length, or one put in
   the wrong place, fails the stage before anything is encoded.

## What was dropped from the first design, and why

The first design (2026-11-14) had tuile splice the pieces itself:
`concat::splice` and `Insert { first, last, key }`, `assemble::gather_with`
fetching the inserts with the segments, and `CompressOrder::inserts`
handing them to the join. `main` settled the same need the other way
(#231): the join is the host's, through `Join` and `join_pieces`, and tuile
knows nothing of the frames a host puts between the render's. The
composite now produces one of those pieces like any other; the splice,
`Insert`, `gather_with` and `CompressOrder::inserts` are not ported, and
`main`'s join is unchanged.

## Tests, and what they do not cover

- `tuile-mp4`: a track's rotation read from each of the four matrices, and
  a track cut to a run of samples keeping their offsets.
- `tuile-farm`:
  - `fetch_range` over three segments with a fourth not rendered: only the
    two that hold the range are fetched, each with its run; a range that
    starts on no key frame is refused with the frame named; one not all
    rendered yet is refused;
  - the piece takes the range's place in the host's join: segments written
    with key frames where `CompositeOrder::key_frames()` says, the range
    fetched, a piece of the range's length joined in its place through
    `gather_joined` — every frame there, the render's on either side;
  - the opacity and zoom curves, and the order's JSON.
- `tuile-film-native`, on any machine: `Service::composite` traced under
  its render, refused before any decode for frames not all rendered yet,
  and for a layer absent from the run store; the layer's cover, rotation,
  views and colour conversions on the CPU.
- On a Mac with `videotoolbox` only (not run by CI nor by the builder,
  which are Linux without a decoder): a still over a range across two
  segments, joined in its place and decoded back (the render's pictures
  outside, the still inside, the fade between; `TUILE_COMPOSITE_PEEK=<dir>`
  writes frames to PNG to look at); a turned portrait clip with its last
  picture held; the whole path on the service (render, composite,
  `compress_joined_by`, decode of the delivered film); a bench.
- Not covered anywhere: the NVDEC path of `decode` (no CUDA on the CI or
  the builder; it is only compiled with `nvenc`), and whether a piece
  encoded on an NVENC card carries the render segments' parameter sets
  byte for byte, which only a card can say.

## Open questions

- Pieces encoded by NVENC must produce the render segments' parameter sets
  byte for byte. They do on VideoToolbox (tested); on NVENC the encoder is
  the same card, driver and settings, so they should, but only a card can
  say. If they do not, the join refuses the piece, naming the mismatch.
- Clips in codecs other than H.264 or HEVC are refused by the composite,
  which fails that range. Whether to skip the layer or fail the film is the
  host's call.
- `/composite` is answered plainly, not in lines like `/segments` and
  `/compress`; a range is a few seconds of work.
