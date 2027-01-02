"""The pilot harvest: footprint windows around the pilot sites, with their inputs and their water labels.

A sample is one footprint tile (`mercator.FOOTPRINT_Z`) seen as its `Window`: the Bing imagery at the
reference level with its margin (what the network reads, `MARGIN_PX` past every edge so that two neighbours
see the same context), the Cesium World Terrain water mask over it, and JRC Global Surface Water occurrence
over it, both resampled to the footprint's own grid (`TILE` a side). Depth and colour labels join later, from
their own sources, keyed by the same window.

Windows are a contiguous block around each site, so that P4 can test the seams on real neighbours. Writing
is idempotent: a sample already on disk is skipped, a new one is written under a temporary name and renamed,
so an interrupted run resumes where it stopped.

    python -m seaml.harvest --env <tuile>/.env --out data/pilot --cache cache [--per-site 500] [--until 07:00]
"""

from __future__ import annotations

import argparse
import datetime as dt
import io
import json
import math
import time
from pathlib import Path
from typing import Any

import numpy as np

from . import jrc, mercator, terrain
from .mercator import TILE, Window
from .sites import SITES

PILOT = {
    "mauritius-le-morne": "reef-lagoon",
    "leman-lavaux": "lake",
    "rhone-avignon": "river",
    "wadden-ameland": "turbid",
    "svalbard-isfjorden": "ice",
    "azores-faial": "ocean",
}


def block(lon: float, lat: float, n: int) -> list[Window]:
    """About `n` footprint windows in a square block centred on the site's tile, nearest first."""
    c = mercator.footprint_of(lon, lat)
    side = max(1, math.ceil(math.sqrt(n)))
    half = side // 2
    cells = [(dx, dy) for dy in range(-half, side - half) for dx in range(-half, side - half)]
    cells.sort(key=lambda d: (d[0] ** 2 + d[1] ** 2, d))
    return [c.neighbour(dx, dy) for dx, dy in cells[:n]]


def imagery(w: Window, bing: Any, cache: Path) -> np.ndarray | None:
    """The window's imagery, (side, side, 3) u8; None when a tile is missing (a hole is not a sample)."""
    from PIL import Image

    out = np.zeros((w.side, w.side, 3), np.uint8)
    for x, y, dx, dy in w.tiles():
        body = bing.tile(w.iz, x, y, cache)
        if body is None:
            return None
        img = np.asarray(Image.open(io.BytesIO(body)).convert("RGB"))
        x0, y0 = max(dx, 0), max(dy, 0)
        x1, y1 = min(dx + TILE, w.side), min(dy + TILE, w.side)
        out[y0:y1, x0:x1] = img[y0 - dy : y1 - dy, x0 - dx : x1 - dx]
    return out


def footprint_grid(w: Window) -> tuple[np.ndarray, np.ndarray]:
    """Longitude and latitude of the centres of the footprint's TILE x TILE cells."""
    s = w.scale
    m = w.margin
    idx = (np.arange(TILE) + 0.5) * s + m
    lons = np.array([w.lonlat(float(i), float(m))[0] for i in idx])
    lats = np.array([w.lonlat(float(m), float(i))[1] for i in idx])
    return np.meshgrid(lons, lats)


def cwt_mask(w: Window, t: terrain.Terrain) -> np.ndarray:
    """The terrain's water mask on the footprint grid: 1 water, 0 land, 255 where the terrain has no tile."""
    lon, lat = footprint_grid(w)
    z = terrain.terrain_level_for(
        mercator.metres_per_pixel(float(lat.mean()), mercator.FOOTPRINT_Z), float(lat.mean())
    )
    out = np.full(lon.shape, 255, np.uint8)
    for zz in range(z, -1, -1):
        todo = out == 255
        if not todo.any():
            break
        for i, j in zip(*np.nonzero(todo)):
            v = t.water_at(float(lon[i, j]), float(lat[i, j]), zz)
            if v is not None:
                out[i, j] = 1 if v else 0
    return out


def jrc_occurrence(w: Window) -> np.ndarray:
    """JRC occurrence (0-100 %, 255 no data) on the footprint grid, nearest pixel.

    A window across a 10-degree edge of the product is read one tile's share at a time.
    """
    lon, lat = footprint_grid(w)
    out = np.full(lon.shape, jrc.NODATA, np.uint8)
    pad = 0.0005
    tx = np.floor(lon / 10.0)
    ty = np.ceil(lat / 10.0)
    for cx, cy in {(float(a), float(b)) for a, b in zip(tx.ravel(), ty.ravel())}:
        sel = (tx == cx) & (ty == cy)
        west = max(float(lon[sel].min()) - pad, cx * 10.0 + 1e-7)
        east = min(float(lon[sel].max()) + pad, cx * 10.0 + 10.0 - 1e-7)
        north = min(float(lat[sel].max()) + pad, cy * 10.0 - 1e-7)
        south = max(float(lat[sel].min()) - pad, cy * 10.0 - 10.0 + 1e-7)
        occ = jrc.occurrence(west, south, east, north)
        if occ is None:
            continue
        h, wd = occ.shape
        cols = np.clip(((lon[sel] - west) / (east - west) * wd).astype(int), 0, wd - 1)
        rows = np.clip(((north - lat[sel]) / (north - south) * h).astype(int), 0, h - 1)
        out[sel] = occ[rows, cols]
    return out


def sample_path(out: Path, site: str, w: Window) -> Path:
    return out / site / f"{w.fz}_{w.fx}_{w.fy}.npz"


def write_once(path: Path, **arrays: np.ndarray) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".part.npz")
    # numpy's stub types the keyword arrays as its `allow_pickle` flag.
    np.savez_compressed(tmp, **arrays)  # type: ignore[arg-type]
    tmp.replace(path)


def deadline(until: str | None) -> float:
    if not until:
        return math.inf
    h, m = map(int, until.split(":"))
    now = dt.datetime.now()
    end = now.replace(hour=h, minute=m, second=0, microsecond=0)
    if end <= now:
        end += dt.timedelta(days=1)
    return end.timestamp()


def main() -> None:
    from aerial.bing import Bing

    ap = argparse.ArgumentParser()
    ap.add_argument("--env", type=Path, required=True)
    ap.add_argument("--out", type=Path, default=Path("data/pilot"))
    ap.add_argument("--cache", type=Path, default=Path("cache"))
    ap.add_argument("--per-site", type=int, default=500)
    ap.add_argument("--until", default=None, help="local HH:MM to stop at")
    ap.add_argument("--sites", default=",".join(PILOT))
    ap.add_argument(
        "--min-water",
        type=float,
        default=0.0,
        help="skip a window whose water share (JRC >= 50 %% or CWT water) is below this",
    )
    ap.add_argument(
        "--exclude",
        type=Path,
        default=None,
        help="a harvest whose windows are never taken here (the review set stays unseen)",
    )
    ap.add_argument(
        "--max-water",
        type=float,
        default=1.0,
        help="skip a window whose water share is above this (open water, for a shore set)",
    )
    ap.add_argument(
        "--keep",
        type=int,
        default=None,
        help="stop a site once this many windows are on disk (default: every candidate)",
    )
    a = ap.parse_args()

    import aerial.bing as ab

    read = ab._token
    ab._token = lambda env=a.env: read(env)  # Bing.connect reads the token from its default path otherwise
    end = deadline(a.until)
    bing = Bing.connect()
    ter = terrain.Terrain.connect(a.cache / "terrain", a.env)
    by_name = {s.name: s for s in SITES}
    journal = a.out / "journal.jsonl"
    a.out.mkdir(parents=True, exist_ok=True)
    t0 = time.time()
    dry_path = a.out / "dry.txt"
    dry = set(dry_path.read_text().split()) if dry_path.exists() else set()
    for name in a.sites.split(","):
        site = by_name[name]
        made = skipped = holes = dried = 0
        for w in block(site.lon, site.lat, a.per_site):
            if time.time() > end:
                print(f"deadline reached at {name}", flush=True)
                return
            if a.keep is not None and made + skipped >= a.keep:
                break
            p = sample_path(a.out, name, w)
            if p.exists():
                skipped += 1
                continue
            key = f"{name}/{p.stem}"
            if a.exclude is not None and (a.exclude / name / p.name).exists():
                continue
            if key in dry:
                dried += 1
                continue
            # The masks first: a dry window costs no imagery request.
            mask = cwt_mask(w, ter)
            occ = jrc_occurrence(w)
            share = float((((occ >= 50) & (occ <= 100)) | (mask == 1)).mean())
            if not a.min_water <= share <= a.max_water:
                dry.add(key)
                with dry_path.open("a") as f:
                    f.write(key + "\n")
                dried += 1
                continue
            img = imagery(w, bing, a.cache / "bing")
            if img is None:
                holes += 1
                continue
            write_once(
                p,
                imagery=img,
                cwt=mask,
                jrc=occ,
                window=np.array([w.fz, w.fx, w.fy, w.iz, w.margin], np.int32),
            )
            made += 1
            with journal.open("a") as j:
                j.write(
                    json.dumps(
                        {
                            "site": name,
                            "kind": PILOT.get(name, site.kind),
                            "fz": w.fz,
                            "fx": w.fx,
                            "fy": w.fy,
                            "cwt_water": float((mask == 1).mean()),
                            "jrc_water": float(((occ >= 50) & (occ <= 100)).mean()),
                            "bing_requests": bing.requests_made,
                            "t": round(time.time() - t0, 1),
                        }
                    )
                    + "\n"
                )
            if made % 25 == 0:
                print(
                    f"{name}: {made} new, {skipped} kept, {holes} holes, {bing.requests_made} Bing requests, "
                    f"{time.time() - t0:.0f}s",
                    flush=True,
                )
        print(f"{name} done: {made} new, {skipped} kept, {holes} holes, {dried} dry", flush=True)


if __name__ == "__main__":
    main()
