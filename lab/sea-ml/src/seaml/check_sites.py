# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Measure each reference site's footprint against the terrain's water mask.

``python -m seaml.check_sites --env <tuile>/.env --cache cache/terrain`` prints one line per site: the footprint
tile, its size in metres, the share of it the water mask calls water, and ``OK`` or ``MOVE`` (less than
``MIN_WATER`` or more than ``MAX_WATER`` of it is water: a reference needs a shore, or at least water, in view —
open-ocean sites are allowed to be all water). Writes ``sites.csv`` next to the cache when asked.
"""

from __future__ import annotations

import argparse
import csv
import math
from pathlib import Path
from typing import Any

from .mercator import TILE, footprint_of, metres_per_pixel
from .sites import SITES, Site
from .terrain import Terrain, terrain_level_for

MIN_WATER = 0.15
MAX_WATER = 0.95
GRID = 32


def _terrain_level(terrain: Terrain, lon: float, lat: float, z: int) -> int | None:
    """The finest level at or above ``z`` whose tile holds a mask: near the poles the terrain stops at about
    level 8 (deeper tiles are 404)."""
    from .terrain import geo_tile_of

    for level in range(z, -1, -1):
        x, y = geo_tile_of(lon, lat, level)
        if terrain.mask(level, x, y) is not None:
            return level
    return None


def _jrc_grid(w: Any, points: list[tuple[float, float]]) -> list[int | None]:
    """JRC occurrence at each lattice point, from one window over the footprint."""
    from . import jrc

    lons = [p[0] for p in points]
    lats = [p[1] for p in points]
    box = (min(lons) - 0.0005, min(lats) - 0.0005, max(lons) + 0.0005, max(lats) + 0.0005)
    try:
        a = jrc.occurrence(*box)
    except ValueError:  # the footprint crosses a 10° tile: read point by point
        return jrc.water_at(points)
    if a is None or a.size == 0:
        return [None] * len(points)
    h, wd = a.shape
    out = []
    for lon, lat in points:
        col = min(wd - 1, max(0, int((lon - box[0]) / (box[2] - box[0]) * wd)))
        row = min(h - 1, max(0, int((box[3] - lat) / (box[3] - box[1]) * h)))
        v = int(a[row, col])
        out.append(None if v == jrc.NODATA else v)
    return out


def water_share(site: Site, terrain: Terrain, use_jrc: bool = True) -> tuple[float, float, float]:
    """Share of the footprint (a GRID x GRID lattice of pixel centres) that is water: by the terrain's mask, by
    JRC occurrence (>= 50 %), and by either. NaN where a source has nothing there."""
    from .jrc import WATER_OCCURRENCE

    w = footprint_of(site.lon, site.lat)
    want = terrain_level_for(metres_per_pixel(site.lat, w.iz) * w.inner / 256.0, site.lat)
    z = _terrain_level(terrain, site.lon, site.lat, want)
    points = [
        w.lonlat(w.margin + (i + 0.5) * w.inner / GRID, w.margin + (j + 0.5) * w.inner / GRID)
        for j in range(GRID)
        for i in range(GRID)
    ]
    t = [None if z is None else terrain.water_at(lon, lat, z) for lon, lat in points]
    j = _jrc_grid(w, points) if use_jrc else [None] * len(points)

    def share(flags: list[bool | None]) -> float:
        known = [f for f in flags if f is not None]
        return sum(known) / len(known) if known else float("nan")

    tw = [None if v is None else v >= 128 for v in t]
    jw = [None if v is None else v >= WATER_OCCURRENCE for v in j]
    either = [None if a is None and b is None else bool(a) or bool(b) for a, b in zip(tw, jw)]
    return share(tw), share(jw), share(either)


MIN_RIVER = 0.05  # a river is a thin line across a footprint of several kilometres
TARGET = (0.25, 0.75)  # where a relocated site is put: as much shore as water
TARGET_RIVER = (0.05, 0.5)


def verdict(site: Site, share: float) -> str:
    if math.isnan(share):  # no mask at all
        return "NO-MASK"
    if share < (MIN_RIVER if site.kind == "river" else MIN_WATER):
        return "MOVE"
    if share > MAX_WATER and site.kind not in ("ocean", "ice"):
        return "MOVE"
    return "OK"


def relocate(site: Site, terrain: Terrain, radius: int = 5) -> tuple[Site, float] | None:
    """The nearest footprint within ``radius`` tiles whose water share falls in the target band, as a site moved
    to that footprint's centre; None when none does. Rings are scanned outwards, so the first hit is the
    nearest (in tiles)."""
    from dataclasses import replace

    lo, hi = TARGET_RIVER if site.kind == "river" else TARGET
    w = footprint_of(site.lon, site.lat)
    for r in range(1, radius + 1):
        best: tuple[float, Site, float] | None = None
        for dy in range(-r, r + 1):
            for dx in range(-r, r + 1):
                if max(abs(dx), abs(dy)) != r:
                    continue
                n = w.neighbour(dx, dy)
                lon, lat = n.lonlat(n.margin + n.inner / 2, n.margin + n.inner / 2)
                cand = replace(site, lon=round(lon, 4), lat=round(lat, 4))
                _, _, share = water_share(cand, terrain)
                if not math.isnan(share) and lo <= share <= hi:
                    closeness = abs(share - (lo + hi) / 2)
                    if best is None or closeness < best[0]:
                        best = (closeness, cand, share)
        if best is not None:
            return best[1], best[2]
    return None


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--env", type=Path, required=True, help="a .env holding TUILE_ION_TOKEN")
    ap.add_argument("--cache", type=Path, default=Path("cache/terrain"))
    ap.add_argument("--csv", type=Path)
    ap.add_argument("--relocate", action="store_true", help="propose a nearby footprint for every MOVE site")
    a = ap.parse_args()
    t = Terrain.connect(a.cache, a.env)
    rows = []
    print(
        f"{'site':30} {'kind':12} {'footprint':16} {'side':>7}  {'terrain':>7} {'jrc':>7} {'either':>7}  verdict"
    )
    for s in SITES:
        w = footprint_of(s.lon, s.lat)
        mask, occ, share = water_share(s, t)
        side_m = metres_per_pixel(s.lat, w.fz) * TILE
        v = verdict(s, share)
        rows.append(
            {
                "site": s.name,
                "kind": s.kind,
                "tile": f"{w.fz}/{w.fx}/{w.fy}",
                "side_m": round(side_m),
                "terrain_mask": round(mask, 3),
                "jrc": round(occ, 3),
                "water": round(share, 3),
                "verdict": v,
            }
        )
        print(
            f"{s.name:30} {s.kind:12} {w.fz}/{w.fx}/{w.fy:<10} {side_m:5.0f} m  {mask:7.1%} {occ:7.1%} "
            f"{share:7.1%}  {v}"
        )
        if v == "MOVE" and a.relocate:
            moved = relocate(s, t)
            if moved is None:
                print(f"  -> no footprint within reach holds a balanced share: move {s.name} by hand")
            else:
                ms, share2 = moved
                print(f"  -> relocate {s.name} to lon {ms.lon}, lat {ms.lat}: water {share2:.1%}")
                rows[-1]["relocated_to"] = f"{ms.lon},{ms.lat}"
    if a.csv:
        with a.csv.open("w", newline="") as f:
            cols = list(dict.fromkeys(k for r in rows for k in r))  # every column, in first-seen order
            wr = csv.DictWriter(f, fieldnames=cols)
            wr.writeheader()
            wr.writerows(rows)


if __name__ == "__main__":
    main()
