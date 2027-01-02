# P1p, first half — the chain end to end, on the Mac (2026-12-20)

The pilot's chain run whole on an Apple M5 Max (MPS, bf16), the GCP GPU quota
being still refused: harvest, split by held-out blocks, training with
checkpoints, export, tract. Its one label is water presence (JRC occurrence of
50 % or more, or the terrain's mask saying water): depth and colour labels are
not collected yet, so this measures the chain, not the depth.

## Harvest

`python -m seaml.harvest`, three streams, 49 min for 2 202 windows
(footprint z13, Bing z14 with a 64-pixel margin: 640² a window).

| Site | Kind | Windows | CWT water | JRC water (≥ 50 %) |
|---|---|---|---|---|
| mauritius-le-morne | reef-lagoon | 202 | 0.56 | 0.54 |
| leman-lavaux | lake | 500 | 0.00 | 0.11 |
| rhone-avignon | river | 500 | 0.01 | 0.01 |
| wadden-ameland | turbid | 363 | 0.45 | 0.37 |
| svalbard-isfjorden | ice | 406 | 0.21 | 0.00 |
| azores-faial | ocean | 231 | 0.80 | 0.74 |

- Windows Bing has no z14 tile in are holes, not samples: 269 of the Azores'
  500, 298 of Mauritius', 94 of Svalbard's (open water far from a coast).
- The two masks complement each other as P0 found: CWT has no inland water
  (Léman 0 %), JRC no sea at 78° N (Svalbard 0 %).
- **The block around a site is mostly land**: 11 % water around the Léman,
  1 % along the Rhône. The dataset proper samples windows by their water
  share, not as a square block (the block stays for P4's seams).
- Fixed on the way: a window across a 10-degree edge of JRC (Mauritius at
  20° S) is read one tile's share at a time.

## Training

`python -m seaml.train_pilot`, U-Net 0.23 M parameters, 1 864 windows in
training and 338 held out (blocks of 4 × 4 footprints), 20 epochs, batch 16,
bf16, checkpoint every 10 min. 20 min in all.

| Epoch | Loss | IoU water (held out) |
|---|---|---|
| 1 | 0.653 | 0.00 |
| 5 | 0.348 | 0.53 |
| 10 | 0.254 | 0.63 |
| 15 | 0.168 | 0.80 |
| 20 | 0.141 | 0.85 |

38–39 windows a second. Full log: `p1p-pilot-mac-log.jsonl`.

## Export

ONNX → NNEF: 846 KB, tract vs PyTorch max |Δ| 2.9e-6 on a 640² window
(`p1p-pilot-mac-export.json`).

## What the pilot has not shown yet

- The L4 under Cloud Batch: cost per hour measured, a forced preemption
  resumed from its checkpoint, GPU occupancy ≥ 85 % (needs the GPU quota).
- Colour, kind and ice: their labels are P1's next step (depth: below).

## Depth (same night, second run)

Labels: EMODnet DTM (~115 m) for Wadden, Azores, Svalbard and the Camargue
edge of the Rhône block; swissBATHY3D for the Léman (to 309.8 m, its known
deepest). Mauritius had no depth label for this run (GEBCO's boxes came after
it). `train_pilot --labels`: water BCE + L1 on log1p depth over 0–30 m +
0.5 × BCE on P(optically deep) beyond, 20 epochs, same split.

Held-out blocks, water texels with a depth label, against the hand rule the
network replaces (`sea_depth_of_colour`, the green channel, applied to the
same imagery averaged to the footprint grid):

| Band | Network MAE | Green-channel rule MAE | Gain | Texels |
|---|---|---|---|---|
| 0–10 m | 1.55 m | 14.03 m | 89 % | 630 634 |
| 10–20 m | 9.16 m | 22.21 m | 59 % | 67 286 |
| 20–30 m | 18.60 m | 27.20 m | 32 % | 53 761 |

| Site | 0–10 m (net / rule) | 10–20 m | 20–30 m |
|---|---|---|---|
| wadden-ameland | 1.18 / 11.75 | 9.28 / 3.38 | — |
| rhone-avignon | 1.41 / 12.96 | — | — |
| leman-lavaux | 2.69 / 28.18 | 4.42 / 25.48 | 12.58 / 25.29 |
| svalbard-isfjorden | 3.14 / 8.43 | 10.63 / 5.81 | 20.30 / 11.28 |
| azores-faial | 5.74 / 83.55 | 5.74 / 72.69 | 15.44 / 63.23 |

F1 of "optically deep" (> 30 m): 0.963. Water IoU fell to 0.62 (0.85 trained
on water alone): the terms are not balanced yet. NNEF 844 KB, tract 2.9e-6.
Log: `p1p-pilot-mac-depth-log.jsonl`.

Read against P3's criteria, on a pilot: the gain over the green-channel rule
(≥ 40 %) holds over 0–20 m; MAE ≤ 1.5 m over 0–10 m is at 1.55 m; MAE ≤ 3 m
over 10–20 m is far (9.2 m), and the network is worse than the rule in
Svalbard's fjord and the Wadden's channels past 10 m. Causes to test, in
order: labels at 115 m against a 19 m footprint (the channels' edges blur),
few texels past 10 m (9 % of the shallow ones), the square blocks' land
share, a network of 0.23 M parameters, loss weights untuned.

## Runs 2 and 3: windows chosen by their water share, a wider network

Two of the causes above taken on: windows kept only when 15 % or more of them
is water (from the masks, before any imagery request), up to 800 a site out of
a 60 × 60 block; a U-Net of 0.51 M parameters (24/48/72/96); GEBCO's boxes as
the depth labels' last resort (Mauritius); 30–40 epochs. Run 2's harvest died
in its three streams when ion's terrain access token expired (about an hour;
renewed on a 401 since `0dde9427`), so run 3 resumed it and trained again on
the whole: 2 908 windows (Azores 548, Léman 144, Mauritius 255, Rhône 361,
Svalbard 800, Wadden 800), 2 490 in training and 418 held out.

| Held out | Run 1 | Run 2 | Run 3 | P3 criterion |
|---|---|---|---|---|
| Water IoU | 0.62 | 0.92 | **0.94** | — (water ≥ 0.90 in the spec) |
| MAE 0–10 m (net / rule) | 1.55 / 14.0 | 2.13 / 21.8 | **2.62 / 21.8** | ≤ 1.5 m |
| MAE 10–20 m | 9.16 / 22.2 | 5.64 / 49.9 | **5.10 / 42.9** | ≤ 3 m |
| MAE 20–30 m | 18.6 / 27.2 | 7.01 / 46.9 | **7.51 / 43.5** | — |
| Gain over the rule, 0–20 m | 89 %, 59 % | 90 %, 89 % | **88 %, 88 %** | ≥ 40 % |
| F1 optically deep | 0.96 | — | 0.91 | ≥ 0.90 |
| NNEF, tract max \|Δ\| | 844 KB, 2.9e-6 | 1.9 MB, 2.9e-6 | 1.9 MB, 1.9e-6 | ≤ 2 MB, ≤ 1e-4 |

Run 3 per site (net / rule MAE, metres):

| Site | 0–10 m | 10–20 m | 20–30 m |
|---|---|---|---|
| wadden-ameland | 1.48 / 12.18 | 6.86 / 36.70 | — |
| leman-lavaux | 2.54 / 27.83 | 11.13 / 25.49 | 17.01 / 25.73 |
| svalbard-isfjorden | 3.39 / 16.01 | 5.10 / 28.51 | 11.77 / 23.06 |
| rhone-avignon | 3.74 / 31.50 | 4.56 / 50.88 | 6.42 / 44.83 |
| azores-faial | 3.28 / 87.59 | 8.71 / 77.13 | 12.13 / 69.18 |
| mauritius-le-morne | 6.59 / 109.14 | 3.96 / 104.73 | 7.17 / 74.93 |

Read on a pilot of six sites:

- The network is now below the green-channel rule everywhere, Svalbard past
  10 m included (worse than the rule in run 1). The gain criterion holds with
  room; the absolute ones (1.5 m, 3 m) do not yet.
- The held-out sets differ from run to run (the windows changed), so the
  0–10 m band is not comparable across runs: run 1's was nearly all Wadden
  flats. Within run 3 it swings between 1.8 and 2.8 m from one epoch to the
  next: the held-out blocks are few (418 windows) and the labels coarse.
- Mauritius's 6.6 m over 0–10 m is GEBCO at 450 m on a lagoon: the label, not
  the network, is the limit there; a finer source (Allen Coral Atlas,
  ICESat-2 ATL24) is what the plan has for reefs.
- Sampled by its water share, the "Rhône" site drifts to the Gulf of Lion: a
  river needs windows along its course, not a block about a point.
- The Léman's block holds 144 windows with water: a lake is its own limit;
  more lakes, not more of one.
