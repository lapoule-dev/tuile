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
- Depth, colour, kind and ice: their labels are P1's next step.
