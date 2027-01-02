# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Web-mercator tiles, the footprint a field is computed for, and the imagery window around it.

A **footprint** is one tile at the reference level (``FOOTPRINT_Z``): the unit a field is inferred and cached
for. Its **window** is the imagery read to infer it: the footprint at ``IMAGERY_Z`` (``2**(IMAGERY_Z -
FOOTPRINT_Z)`` tiles a side) plus ``MARGIN_PX`` imagery pixels on every side, so that two contiguous footprints
see the same context at their shared edge (the margin must be at least the network's receptive field).
"""

from __future__ import annotations

import math
from dataclasses import dataclass

TILE = 256
FOOTPRINT_Z = 13
IMAGERY_Z = 14
MARGIN_PX = 64
EARTH_M = 2 * math.pi * 6378137.0


def lonlat_to_pixel(lon: float, lat: float, z: int) -> tuple[float, float]:
    """Global pixel coordinates at zoom ``z`` (256-pixel tiles), x east, y south."""
    n = TILE * (1 << z)
    s = math.sin(math.radians(max(-85.05112878, min(85.05112878, lat))))
    x = (lon + 180.0) / 360.0 * n
    y = (0.5 - math.log((1 + s) / (1 - s)) / (4 * math.pi)) * n
    return x, y


def pixel_to_lonlat(px: float, py: float, z: int) -> tuple[float, float]:
    n = TILE * (1 << z)
    lon = px / n * 360.0 - 180.0
    lat = math.degrees(math.atan(math.sinh(math.pi * (1 - 2 * py / n))))
    return lon, lat


def tile_of(lon: float, lat: float, z: int) -> tuple[int, int]:
    x, y = lonlat_to_pixel(lon, lat, z)
    n = 1 << z
    return min(n - 1, int(x // TILE)), min(n - 1, int(y // TILE))


def metres_per_pixel(lat: float, z: int) -> float:
    return EARTH_M * math.cos(math.radians(lat)) / (TILE * (1 << z))


@dataclass(frozen=True)
class Window:
    """The imagery window of the footprint tile ``(fz, fx, fy)``."""

    fz: int
    fx: int
    fy: int
    iz: int = IMAGERY_Z
    margin: int = MARGIN_PX

    def __post_init__(self) -> None:
        if self.iz < self.fz:
            raise ValueError("imagery level below the footprint's")

    @property
    def scale(self) -> int:
        return 1 << (self.iz - self.fz)

    @property
    def inner(self) -> int:
        """Side of the footprint in imagery pixels."""
        return TILE * self.scale

    @property
    def side(self) -> int:
        return self.inner + 2 * self.margin

    @property
    def origin(self) -> tuple[int, int]:
        """Global imagery pixel of the window's top-left corner (may lie outside the world in x: it wraps)."""
        return self.fx * self.inner - self.margin, self.fy * self.inner - self.margin

    def tiles(self) -> list[tuple[int, int, int, int]]:
        """``(x, y, dx, dy)``: every imagery tile the window touches, with the window pixel its top-left lands
        on. ``x`` is wrapped around the antimeridian; rows past the poles are left out."""
        ox, oy = self.origin
        n = 1 << self.iz
        out = []
        for ty in range(math.floor(oy / TILE), math.floor((oy + self.side - 1) / TILE) + 1):
            if ty < 0 or ty >= n:
                continue
            for tx in range(math.floor(ox / TILE), math.floor((ox + self.side - 1) / TILE) + 1):
                out.append((tx % n, ty, tx * TILE - ox, ty * TILE - oy))
        return out

    def lonlat(self, wx: float, wy: float) -> tuple[float, float]:
        """Longitude and latitude of window pixel ``(wx, wy)`` (pixel corners at integers)."""
        ox, oy = self.origin
        return pixel_to_lonlat(ox + wx, oy + wy, self.iz)

    def neighbour(self, dx: int, dy: int) -> Window:
        n = 1 << self.fz
        return Window(self.fz, (self.fx + dx) % n, self.fy + dy, self.iz, self.margin)


def footprint_of(lon: float, lat: float, fz: int = FOOTPRINT_Z) -> Window:
    x, y = tile_of(lon, lat, fz)
    return Window(fz, x, y)
