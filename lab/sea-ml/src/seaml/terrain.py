# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The terrain's water mask, read from quantized-mesh tiles the way ``tuile-terrain`` reads them.

The terrain is tiled geographically (TMS, EPSG:4326): level ``z`` has ``2**(z+1)`` columns from 180° W and
``2**z`` rows from 90° S, northward. The ``watermask`` extension (id 2) is one byte for a tile of one coverage,
or 256 x 256 bytes from the north-west corner, west to east then north to south; 0 is land, 255 water. Any other
length is ignored, as ``tuile-terrain`` ignores it. Tiles are asked with the extension in the query
(``v=1.2.0&extensions=watermask``) and arrive with their transport encoding undone by the HTTP client.

Secrets: the ion token is read from a ``.env`` into memory only (``aerial.bing._token``); the asset's access
token only ever goes in a request header. Neither is printed, logged, written or put in an error.
"""

from __future__ import annotations

import math
import struct
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np
import requests

EXT_WATERMASK = 2
MASK_SIDE = 256
WATER = 255
ION_TERRAIN = "https://api.cesium.com/v1/assets/1/endpoint"
UA = "tuile-sea-lab/0.1 (research dataset)"
HEADER_BYTES = 88


class TerrainError(RuntimeError):
    pass


def _zigzag_skip(buf: memoryview, pos: int, count: int) -> int:
    return pos + 2 * count


def watermask_of(tile: bytes) -> np.ndarray | None:
    """The tile's water mask as a ``(256, 256)`` uint8 grid (a uniform mask is broadcast), or None."""
    b = memoryview(tile)
    if len(b) < HEADER_BYTES + 4:
        raise TerrainError("quantized-mesh truncated reading the header")
    pos = HEADER_BYTES
    (vertices,) = struct.unpack_from("<I", b, pos)
    pos += 4
    for _ in range(3):  # u, v, height
        pos = _zigzag_skip(b, pos, vertices)
    wide = vertices > 65536
    isz = 4 if wide else 2
    if wide:
        pos += (4 - pos % 4) % 4
    (triangles,) = struct.unpack_from("<I", b, pos)
    pos += 4 + 3 * triangles * isz
    for _ in range(4):  # west, south, east, north edges
        (count,) = struct.unpack_from("<I", b, pos)
        pos += 4 + count * isz
    if pos > len(b):
        raise TerrainError("quantized-mesh truncated before its extensions")
    mask = None
    while pos < len(b):
        if pos + 5 > len(b):
            raise TerrainError("quantized-mesh truncated reading an extension")
        ext_id = b[pos]
        (length,) = struct.unpack_from("<I", b, pos + 1)
        payload = b[pos + 5 : pos + 5 + length]
        if len(payload) != length:
            raise TerrainError("quantized-mesh truncated reading an extension's data")
        pos += 5 + length
        if ext_id == EXT_WATERMASK:
            if length == 1:
                mask = np.full((MASK_SIDE, MASK_SIDE), payload[0], dtype=np.uint8)
            elif length == MASK_SIDE * MASK_SIDE:
                mask = np.frombuffer(payload, dtype=np.uint8).reshape(MASK_SIDE, MASK_SIDE).copy()
    return mask


def geo_tile_of(lon: float, lat: float, z: int) -> tuple[int, int]:
    """TMS geographic tile holding a point (row 0 at the south)."""
    size = 180.0 / (1 << z)
    x = min((2 << z) - 1, int((lon + 180.0) // size))
    y = min((1 << z) - 1, int((lat + 90.0) // size))
    return x, y


def geo_tile_bounds(x: int, y: int, z: int) -> tuple[float, float, float, float]:
    """``(west, south, east, north)`` in degrees."""
    size = 180.0 / (1 << z)
    return -180.0 + x * size, -90.0 + y * size, -180.0 + (x + 1) * size, -90.0 + (y + 1) * size


def mask_value(mask: np.ndarray, x: int, y: int, z: int, lon: float, lat: float) -> int:
    """The mask byte at a point inside tile ``(x, y, z)``, nearest texel."""
    w, s, e, n = geo_tile_bounds(x, y, z)
    col = min(MASK_SIDE - 1, max(0, int((lon - w) / (e - w) * MASK_SIDE)))
    row = min(MASK_SIDE - 1, max(0, int((n - lat) / (n - s) * MASK_SIDE)))
    return int(mask[row, col])


@dataclass
class Terrain:
    """Terrain tiles through ion asset 1, cached as ``cache/z/x/y.terrain`` (a missing tile as ``.none``)."""

    base: str
    session: requests.Session
    cache: Path
    masks: dict[tuple[int, int, int], np.ndarray | None] = field(default_factory=dict)
    env: Path | None = None  # kept to renew the access token, which ion issues for about an hour

    @classmethod
    def connect(cls, cache: Path, env: Path) -> Terrain:
        from aerial import bing  # the token reader of the aerial lab: memory only, never printed

        s = requests.Session()
        s.headers["User-Agent"] = UA
        try:
            r = s.get(ION_TERRAIN, headers={"Authorization": f"Bearer {bing._token(env)}"}, timeout=60)
        except requests.RequestException:
            raise TerrainError("ion terrain endpoint request failed") from None
        if r.status_code != 200:
            raise TerrainError(f"ion terrain endpoint answered HTTP {r.status_code}")
        body = r.json()
        base, access = body.get("url"), body.get("accessToken")
        if not base or not access:
            raise TerrainError("ion terrain endpoint has no url or access token")
        s.headers["Authorization"] = f"Bearer {access}"
        return cls(base if base.endswith("/") else base + "/", s, cache, env=env)

    def renew(self) -> None:
        """A fresh access token from ion, on the same session (the old one expired)."""
        if self.env is None:
            raise TerrainError("terrain access expired and no env to renew it from")
        fresh = Terrain.connect(self.cache, self.env)
        self.base = fresh.base
        self.session.headers["Authorization"] = fresh.session.headers["Authorization"]

    def _get(self, z: int, x: int, y: int) -> requests.Response:
        try:
            return self.session.get(
                f"{self.base}{z}/{x}/{y}.terrain",
                params={"v": "1.2.0", "extensions": "watermask"},
                headers={"Accept": "application/vnd.quantized-mesh;extensions=watermask"},
                timeout=60,
            )
        except requests.RequestException:
            raise TerrainError(f"terrain tile {z}/{x}/{y} request failed") from None

    def tile(self, z: int, x: int, y: int) -> bytes | None:
        p = self.cache / str(z) / str(x) / f"{y}.terrain"
        none = p.with_suffix(".none")
        if p.exists():
            return p.read_bytes()
        if none.exists():
            return None
        r = self._get(z, x, y)
        if r.status_code == 401:  # the access token ion issued has expired: renew it once
            self.renew()
            r = self._get(z, x, y)
        p.parent.mkdir(parents=True, exist_ok=True)
        if r.status_code == 404:
            none.touch()
            return None
        if r.status_code != 200:
            raise TerrainError(f"terrain tile {z}/{x}/{y} answered HTTP {r.status_code}")
        tmp = p.with_suffix(".part")
        tmp.write_bytes(r.content)
        tmp.replace(p)
        return r.content

    def mask(self, z: int, x: int, y: int) -> np.ndarray | None:
        key = (z, x, y)
        if key not in self.masks:
            t = self.tile(z, x, y)
            self.masks[key] = None if t is None else watermask_of(t)
        return self.masks[key]

    def water_at(self, lon: float, lat: float, z: int) -> int | None:
        x, y = geo_tile_of(lon, lat, z)
        m = self.mask(z, x, y)
        return None if m is None else mask_value(m, x, y, z, lon, lat)


def terrain_level_for(metres: float, lat: float) -> int:
    """The coarsest terrain level whose mask texel is no larger than ``metres`` at ``lat``."""
    z = 0
    while (
        180.0 / (1 << z) / MASK_SIDE * 111_320.0 * max(0.05, math.cos(math.radians(lat))) > metres and z < 15
    ):
        z += 1
    return z
