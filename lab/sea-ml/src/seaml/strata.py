# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""How the dataset is stratified, how many samples each cell must hold, and which split a place belongs to.

A sample's **cell** is ``(kind, latitude band, depth bin, turbidity bin, season)``. Cells that cannot exist (ice
on the equator, a reef at 70° N) are not asked for: ``feasible`` says which are. The acceptance of the dataset is
that every feasible cell the world actually has holds at least ``MIN_PER_CELL`` samples — ``coverage`` reports
it.

Splits are by **spatial block**: a block is ``BLOCK_DEG`` degrees a side, and its split is drawn from a hash of
the block, so every sample of a block lands in the same split and no test place has a neighbour in training.
``TEST_SHARE`` of the blocks are test, ``VAL_SHARE`` validation. Reference sites (``sites.SITES``) are always test.
"""

from __future__ import annotations

import hashlib
import math
from collections import Counter
from collections.abc import Iterable
from dataclasses import dataclass

from .sites import KINDS, SITES

BLOCK_DEG = 2.0
TEST_SHARE = 0.15
VAL_SHARE = 0.08
MIN_PER_CELL = 200
DEPTH_BINS = (0.0, 2.0, 5.0, 10.0, 20.0, 30.0, math.inf)  # the last bin is "optically deep"
TURBIDITY_BINS = ("clear", "moderate", "turbid")
SEASONS = ("djf", "mam", "jja", "son")
BANDS = tuple(range(-6, 6))  # 15-degree latitude bands, south to north


@dataclass(frozen=True)
class Cell:
    kind: str
    band: int
    depth: int
    turbidity: str
    season: str


def band_of(lat: float) -> int:
    return max(-6, min(5, int((lat + 90.0) // 15.0) - 6))


def depth_bin(depth_m: float) -> int:
    for i in range(len(DEPTH_BINS) - 1):
        if DEPTH_BINS[i] <= depth_m < DEPTH_BINS[i + 1]:
            return i
    return len(DEPTH_BINS) - 2


def season_of(month: int, lat: float) -> str:
    """The meteorological season, flipped in the southern hemisphere so that ``djf`` is always winter."""
    s = SEASONS[(month % 12) // 3]
    if lat < 0:
        s = SEASONS[(SEASONS.index(s) + 2) % 4]
    return s


def feasible(c: Cell) -> bool:
    if c.kind == "ice":
        polar = c.band <= -5 or c.band >= 4  # beyond 60°: ice the year round
        cold = c.band <= -3 or c.band >= 2  # beyond 30° (45° south): lakes and seas freeze outside summer
        return polar or (cold and c.season != "jja")
    if c.kind == "reef-lagoon":
        return -3 <= c.band <= 1 and c.depth <= 4
    if c.kind == "river":
        return c.depth <= 3
    if c.kind == "turbid":
        return c.turbidity != "clear" and c.depth <= 4
    return True


def cells() -> list[Cell]:
    return [
        c
        for c in (
            Cell(k, b, d, t, s)
            for k in KINDS
            for b in BANDS
            for d in range(len(DEPTH_BINS) - 1)
            for t in TURBIDITY_BINS
            for s in SEASONS
        )
        if feasible(c)
    ]


def block_of(lon: float, lat: float) -> tuple[int, int]:
    return math.floor((lon + 180.0) / BLOCK_DEG), math.floor((lat + 90.0) / BLOCK_DEG)


def _site_blocks() -> set[tuple[int, int]]:
    return {block_of(s.lon, s.lat) for s in SITES}


def split_of(lon: float, lat: float) -> str:
    b = block_of(lon, lat)
    if b in _site_blocks():
        return "test"
    h = int.from_bytes(hashlib.sha256(f"seaml-block/{b[0]}/{b[1]}".encode()).digest()[:8], "big") / 2.0**64
    if h < TEST_SHARE:
        return "test"
    if h < TEST_SHARE + VAL_SHARE:
        return "val"
    return "train"


def coverage(samples: Iterable[Cell]) -> dict[Cell, int]:
    """Count per cell, every feasible cell listed (zero included)."""
    n = Counter(samples)
    return {c: n.get(c, 0) for c in cells()}


def short_cells(samples: Iterable[Cell], present: set[Cell] | None = None) -> list[tuple[Cell, int]]:
    """Feasible cells holding fewer than ``MIN_PER_CELL`` samples. ``present``: the cells the world was found to
    have (from the candidate pool); a cell the world does not have is not short."""
    cov = coverage(samples)
    return sorted(
        ((c, k) for c, k in cov.items() if k < MIN_PER_CELL and (present is None or c in present)),
        key=lambda ck: (ck[0].kind, ck[0].band, ck[0].depth, ck[0].turbidity, ck[0].season),
    )
