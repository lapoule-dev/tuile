<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# sea-ml — learned parameters for the procedural sea (lab)

The lab behind `docs/explorations/learned-water-parameters.md`: reference sites, the labelled dataset, training,
export to tract. Lab tools only, never shipped. It reuses `lab/esrgan-aerial` (the ion token reader, the
harvest's conventions) rather than copying it.

## What is here

- `seaml.sites`: 44 reference sites, every water kind (ocean, reef-lagoon, lake, river, turbid, ice) and every
  latitude band from the Antarctic Peninsula to Svalbard.
- `seaml.check_sites`: measures each site's footprint (one tile at the reference level, `seaml.mercator`)
  against the terrain's water mask and JRC Global Surface Water, and proposes a nearby footprint for a site
  whose view holds too little or too much water (`--relocate`).
- `seaml.terrain`: the terrain's `watermask` extension read from quantized-mesh tiles, as `tuile-terrain` reads
  it.
- `seaml.jrc`: JRC occurrence read by window over HTTP, with no 10° tile downloaded.
- `seaml.sources`: every label source with its licence and attribution. `assert_trainable` refuses
  non-commercial, share-alike and unread licences.
- `seaml.strata`: the dataset's cells (kind × 15° band × depth × turbidity × season), its quotas, and the split
  by 2° spatial block. Reference sites are always test.
- `seaml.batch`: Cloud Batch job specs. They run on Spot only, retry preemption (exit 50001) up to 3 times, run
  tasks of at most 4 h, and write their outputs once (`if_generation_match=0`). Nothing here submits a job.

## Run

```sh
python -m venv .venv && .venv/bin/pip install numpy pandas pyarrow requests pillow rasterio pytest
.venv/bin/python -m pytest -q
PYTHONPATH=src:../esrgan-aerial/src .venv/bin/python -m seaml.check_sites \
    --env <tuile>/.env --cache cache/terrain --csv data/sites-check.csv [--relocate]
```

## Findings so far (2026-12-20)

- **The terrain's water mask only knows the sea.**
  - Lakes, rivers and fjords read as land at every level from 6 to 12: Lake Geneva 0 % against 88 % in JRC,
    Lake Baikal 0 % against 43 %, Geirangerfjord 0 % against 29 %.
  - The procedural sea is drawn only where that mask says water, so lakes and rivers have none today.
  - Water presence becomes an output of the model, labelled by JRC.
- **Towards the poles the terrain stops near level 8.** Deeper tiles are 404, and the mask is read coarser
  there.
- **All 44 sites now hold a shore in view** (`results/p0-sites-check.csv`).
  - 13 were moved by `--relocate` to the nearest footprint with a balanced share.
  - Two were moved by hand: the North Malé atoll, and Heron Island, replaced by Whitehaven, Whitsundays.

## Licences

Code: MIT OR Apache-2.0. Data are not committed (`data/`, `cache/`). Each label source's licence is in
`seaml.sources`. The imagery and terrain are used under the written authorisation the project owner holds.
