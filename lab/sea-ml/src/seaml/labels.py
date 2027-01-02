"""Depth labels for harvested windows, from the open bathymetries, on each window's footprint grid.

A label is written next to the sample, under the same name in a labels tree: `depth` in metres below the
water's surface (float16, NaN where the source says nothing or the ground stands above the water), and
`source`, the code of the product it came from (0 none). Sources are read over the site's whole block in one
request and cached, then sampled at the footprint grid's cell centres (bilinear, NaN-aware).

- EMODnet Bathymetry DTM (`emodnet`): European seas, 1/16 arc-minute (~115 m), WCS 2.0.1, CC BY 4.0.
- GEBCO 2024 (`gebco`): the whole globe at 15 arc-seconds (~450 m), public domain with attribution; boxes
  around each site cut by the Spot job `seaml.jobs_gebco` and copied to `<cache>/gebco2024/<site>.tif`.
  The last resort: any finer source overrides it.
- swissBATHY3D (`swissbathy3d`): the Swiss lakes' beds, 2 m in LV95 with LN02 heights, swisstopo (open
  data, attribution); depth is the lake's mean level less the bed. It takes precedence where it has data.

The marine products give heights above the sea, so a lake never takes its depth from them (Michigan's surface
stands at 176 m: its bed at -5 m is 181 m of water, not 5). Nor does ground known to be dry: a polder lies
below the sea without being under water.

    python -m seaml.labels --data data/pilot --out data/pilot-labels --cache cache/labels
"""

from __future__ import annotations

import argparse
import json
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import requests

from .harvest import footprint_grid, write_once
from .mercator import Window
from .sites import SITES

UA = "tuile-sea-lab/0.1 (research dataset)"
EMODNET = "https://ows.emodnet-bathymetry.eu/wcs"
SOURCES = {"none": 0, "emodnet": 1, "swissbathy3d": 2, "gebco": 3}

# Site -> (swissBATHY3D lake directory under the cache, the lake's mean level in metres LN02).
LAKES = {"leman-lavaux": ("swissbathy3d/lacleman", 372.0)}
# Where the marine products say nothing true: the lakes, and the Loire at Saumur, where EMODnet still answers
# (0.2 m in the median, far from any sea).
INLAND = {s.name for s in SITES if s.kind == "lake"} | {"loire-saumur"}
_MOSAICS: dict[str, tuple[np.ndarray, float, float, float]] = {}


@dataclass
class Grid:
    """A raster in geographic degrees: `values` north row first, cell `res` degrees, top-left corner."""

    values: np.ndarray
    west: float
    north: float
    res_x: float
    res_y: float

    def sample(self, lon: np.ndarray, lat: np.ndarray) -> np.ndarray:
        """Bilinear at (lon, lat), NaN outside or where any corner is NaN."""
        fx = (lon - self.west) / self.res_x - 0.5
        fy = (self.north - lat) / self.res_y - 0.5
        h, w = self.values.shape
        x0, y0 = np.floor(fx).astype(int), np.floor(fy).astype(int)
        tx, ty = fx - x0, fy - y0
        ok = (x0 >= 0) & (y0 >= 0) & (x0 + 1 < w) & (y0 + 1 < h)
        x0c, y0c = np.clip(x0, 0, w - 2), np.clip(y0, 0, h - 2)
        v = self.values
        a, b = v[y0c, x0c], v[y0c, x0c + 1]
        c, d = v[y0c + 1, x0c], v[y0c + 1, x0c + 1]
        out = (a * (1 - tx) + b * tx) * (1 - ty) + (c * (1 - tx) + d * tx) * ty
        return np.where(ok, out, np.nan)


def emodnet(west: float, south: float, east: float, north: float, cache: Path) -> Grid | None:
    """The EMODnet DTM over a box (elevation, metres, negative under the sea), cached as GeoTIFF."""
    import rasterio

    name = f"emodnet_{west:.4f}_{south:.4f}_{east:.4f}_{north:.4f}.tif"
    path = cache / name
    if not path.exists():
        r = requests.get(
            EMODNET,
            params=[
                ("service", "WCS"),
                ("version", "2.0.1"),
                ("request", "GetCoverage"),
                ("coverageId", "emodnet__mean"),
                ("format", "image/tiff"),
                ("subset", f"Long({west},{east})"),
                ("subset", f"Lat({south},{north})"),
            ],
            headers={"User-Agent": UA},
            timeout=600,
        )
        if r.status_code != 200 or not r.content.startswith((b"II", b"MM")):
            return None  # outside the product, or the service refused: no label, not an error
        cache.mkdir(parents=True, exist_ok=True)
        tmp = path.with_suffix(".part")
        tmp.write_bytes(r.content)
        tmp.replace(path)
    with rasterio.open(path) as ds:
        a = ds.read(1).astype(np.float32)
        if ds.nodata is not None:
            a[a == ds.nodata] = np.nan
        t = ds.transform
        return Grid(a, t.c, t.f, t.a, -t.e)


def swissbathy(lake_dir: Path, step: int = 10) -> tuple[np.ndarray, float, float, float]:
    """The lake bed's mosaic at `step` times its cell (averaged), LV95: (heights north row first, west, north, cell)."""
    import rasterio

    tiles = sorted(lake_dir.glob("*.asc"))
    if not tiles:
        raise FileNotFoundError(lake_dir)
    heads = []
    for t in tiles:
        with rasterio.open(t) as ds:
            heads.append((t, ds.bounds, ds.res[0]))
    cell = heads[0][2] * step
    west = min(b.left for _, b, _ in heads)
    north = max(b.top for _, b, _ in heads)
    east = max(b.right for _, b, _ in heads)
    south = min(b.bottom for _, b, _ in heads)
    w, h = int(np.ceil((east - west) / cell)), int(np.ceil((north - south) / cell))
    total = np.zeros((h, w), np.float64)
    count = np.zeros((h, w), np.float64)
    for t, b, res in heads:
        with rasterio.open(t) as ds:
            a = ds.read(1, masked=True).astype(np.float64)
        ys, xs = np.nonzero(~np.ma.getmaskarray(a))
        if xs.size == 0:
            continue
        gx = ((b.left + (xs + 0.5) * res - west) // cell).astype(int)
        gy = ((north - (b.top - (ys + 0.5) * res)) // cell).astype(int)
        np.add.at(total, (gy, gx), a.data[ys, xs])
        np.add.at(count, (gy, gx), 1.0)
    with np.errstate(invalid="ignore"):
        mosaic = np.where(count > 0, total / count, np.nan).astype(np.float32)
    return mosaic, west, north, cell


def lake_depth(site: str, lon: np.ndarray, lat: np.ndarray, cache: Path) -> np.ndarray | None:
    """Depth from swissBATHY3D at (lon, lat) for a site on a Swiss lake; None for any other site."""
    if site not in LAKES:
        return None
    from rasterio.warp import transform

    rel, level = LAKES[site]
    if site not in _MOSAICS:
        _MOSAICS[site] = swissbathy(cache / rel)
    mosaic, west, north, cell = _MOSAICS[site]
    xs, ys = transform("EPSG:4326", "EPSG:2056", lon.ravel().tolist(), lat.ravel().tolist())
    g = Grid(mosaic, west, north, cell, cell)
    bed = g.sample(np.asarray(xs).reshape(lon.shape), np.asarray(ys).reshape(lon.shape))
    return np.where(bed < level, level - bed, np.nan)


def gebco(site: str, cache: Path) -> Grid | None:
    """The site's GEBCO box (elevation, metres), or None when the job has not cut it."""
    import rasterio

    path = cache / "gebco2024" / f"{site}.tif"
    if not path.exists():
        return None
    with rasterio.open(path) as ds:
        a = ds.read(1).astype(np.float32)
        t = ds.transform
        return Grid(a, t.c, t.f, t.a, -t.e)


def depth_of(elevation: np.ndarray) -> np.ndarray:
    """Depth below the surface from an elevation (metres, negative under the sea); NaN above it."""
    return np.where(elevation < 0, -elevation, np.nan)


def dry(jrc: np.ndarray, cwt: np.ndarray) -> np.ndarray:
    """Where the sample knows the ground and neither source calls it water (as `train_pilot` reads them)."""
    water = ((jrc >= 50) & (jrc <= 100)) | (cwt == 1)
    return ((jrc <= 100) | (cwt != 255)) & ~water


def windows_of(site_dir: Path) -> list[tuple[Path, Window]]:
    out = []
    for f in sorted(site_dir.glob("*.npz")):
        if f.name.endswith(".part.npz"):
            continue
        fz, fx, fy = map(int, f.stem.split("_"))
        out.append((f, Window(fz, fx, fy)))
    return out


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", type=Path, default=Path("data/pilot"))
    ap.add_argument("--out", type=Path, default=Path("data/pilot-labels"))
    ap.add_argument("--cache", type=Path, default=Path("cache/labels"))
    a = ap.parse_args()
    for site_dir in sorted(p for p in a.data.iterdir() if p.is_dir()):
        wins = windows_of(site_dir)
        if not wins:
            continue
        grids = [footprint_grid(w) for _, w in wins]
        west = min(float(g[0].min()) for g in grids) - 0.01
        east = max(float(g[0].max()) for g in grids) + 0.01
        south = min(float(g[1].min()) for g in grids) - 0.01
        north = max(float(g[1].max()) for g in grids) + 0.01
        inland = site_dir.name in INLAND
        src = None if inland else emodnet(west, south, east, north, a.cache)
        world = None if inland else gebco(site_dir.name, a.cache)
        made = labelled = 0
        for (f, _w), (lon, lat) in zip(wins, grids):
            p = a.out / site_dir.name / f.name
            if p.exists():
                continue
            depth = np.full(lon.shape, np.nan, np.float32)
            source = np.zeros(lon.shape, np.uint8)
            if world is not None:
                d = depth_of(world.sample(lon, lat))
                hit = np.isfinite(d)
                depth[hit], source[hit] = d[hit], SOURCES["gebco"]
            if src is not None:
                d = depth_of(src.sample(lon, lat))
                hit = np.isfinite(d)
                depth[hit], source[hit] = d[hit], SOURCES["emodnet"]
            lake = lake_depth(site_dir.name, lon, lat, a.cache)
            if lake is not None:
                hit = np.isfinite(lake)
                depth[hit], source[hit] = lake[hit], SOURCES["swissbathy3d"]
            with np.load(f) as d:
                land = dry(d["jrc"], d["cwt"])
            depth[land], source[land] = np.nan, SOURCES["none"]
            write_once(p, depth=depth.astype(np.float16), source=source)
            made += 1
            labelled += int(np.isfinite(depth).any())
        print(
            json.dumps(
                {
                    "site": site_dir.name,
                    "windows": made,
                    "with_depth": labelled,
                    "emodnet": src is not None,
                    "gebco": world is not None,
                }
            ),
            flush=True,
        )


if __name__ == "__main__":
    main()
