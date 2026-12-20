# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""JRC Global Surface Water occurrence (Pekel et al. 2016, v1.4, 1984-2021), read by window over HTTP.

The occurrence is the share of valid observations in which a 0.00025° pixel (about 25 m) was water, 0-100; 255 is
no data. It is published as 10° GeoTIFF tiles, internally tiled and LZW-compressed, so a window is read without
the tile: ``occurrence_<lon><E|W>_<lat><N|S>v1_4_2021.tif`` names a tile by its **west** longitude and **north**
latitude. Licence: Copernicus, free and without restriction of use; credit "Source: EC JRC/Google".

Why it is needed: the terrain's water mask marks the sea only. Lakes and rivers read as land at every level
(measured on Lake Geneva, Lake Tahoe and Lake Baikal, levels 6 to 12, 2026-12-20), so the presence of inland
water has to come from here.
"""

from __future__ import annotations

import math
from functools import lru_cache
from typing import Any

import numpy as np

BASE = "https://storage.googleapis.com/global-surface-water/downloads2021/occurrence/"
NODATA = 255
WATER_OCCURRENCE = 50


def tile_name(lon: float, lat: float) -> str:
    west = math.floor(lon / 10.0) * 10
    north = math.floor(lat / 10.0) * 10 + 10
    ew = f"{abs(west)}{'E' if west >= 0 else 'W'}"
    ns = f"{abs(north)}{'N' if north >= 0 else 'S'}"  # the tile whose north edge is the equator is "0N"
    return f"occurrence_{ew}_{ns}v1_4_2021.tif"


@lru_cache(maxsize=32)
def _open(name: str) -> Any:
    import rasterio

    try:
        return rasterio.open("/vsicurl/" + BASE + name)
    except rasterio.errors.RasterioIOError:
        return None  # outside the product (the open ocean, Antarctica)


def occurrence(west: float, south: float, east: float, north: float) -> np.ndarray | None:
    """Occurrence over a box that lies inside one 10° tile, north row first; None outside the product."""
    from rasterio.windows import from_bounds

    name = tile_name((west + east) / 2.0, (south + north) / 2.0)
    if tile_name(west + 1e-9, north - 1e-9) != tile_name(east - 1e-9, south + 1e-9):
        raise ValueError("box crosses a 10° tile: split it")
    ds = _open(name)
    if ds is None:
        return None
    return ds.read(
        1, window=from_bounds(west, south, east, north, ds.transform), boundless=True, fill_value=NODATA
    )


def water_at(points: list[tuple[float, float]]) -> list[int | None]:
    """Occurrence at each point (nearest pixel); None where the product has no data."""
    out: list[int | None] = []
    for lon, lat in points:
        d = 0.000125
        a = occurrence(lon - d, lat - d, lon + d, lat + d)
        if a is None or a.size == 0 or int(a.flat[0]) == NODATA:
            out.append(None)
        else:
            out.append(int(a.flat[0]))
    return out
