# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""A generator of synthetic runs, laid out as §3.2 says. TEST SUPPORT AND NOTEBOOK SUPPORT ONLY.

No run of the bench exists yet. These runs are invented, deterministic from a seed, and carry KNOWN planted effects so
that each notebook has something true to show. Nothing here describes the real engine: the numbers say nothing about
it, and no conclusion may be drawn from them. When a real store exists the notebooks read it instead.

Each run is one file, `session.mcap` (§3.4), written with the `mcap` package: the raw topics the lifecycle is read
from (`/budget/*`, `/fetch/*`, §3.6), the flight carried from the tape (`/flight/*`), `/anomalies`, and the summary and
manifest metadata records, the manifest last. The lifecycle is not written: the reader derives it, and the summary's
`download_delay` is computed from that derivation, as the checker would. Not written: `/video`, the aux planes,
`/viewer/*`, `/server/requests` and the other topics of §3.4 that the lab does not read.

Three engine versions fly one scenario (hold, path, zoom out, zoom in, orbit), three valid repetitions each:

- ``BASELINE``: nothing planted.
- ``SLOW_FINE``: the budget queue is ``FINE_DELAY`` times longer for tiles of level ``FINE_LEVEL`` and finer, so the
  download delay grows with depth (waterfall); the texture-late holes grow with it.
- ``HOLEY``: a hole episode over tape instants ``HOLE_EPISODE``, where the flight is fast and low (deficit along the
  trajectory), and five times more flicker after a cancel (anatomy of swaps).

For every version the screen is more often wrong while zooming in and orbiting, and the size of a visible change grows
with the level gap, most when a coarser level comes back, and more after a cancel.

The last version also has one invalid repetition (``readback_full``, figures inflated tenfold so that counting it would
show) and its replacement; ``SLOW_FINE`` has one unfinished run (a complete session that carries no manifest record).
The scenario's objects are not generated: the flight is read from the sessions.
"""

from __future__ import annotations

import hashlib
import io
import json
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np
import numpy.typing as npt
import pandas as pd
from mcap.writer import CompressionType, Writer

from .analysis import download_delay_figure, waits
from .lifecycle import CLOCK, DECISIONS, DRAW, EVENTS, FETCH_CANCELS, FETCH_DONE, FRAME, NEED, derive
from .session import MANIFEST_RECORD, RECORD_SCHEMA, SUMMARY_RECORD, Json
from .tables import ANOMALIES, ANOMALIES_TOPIC, DETECTORS, FLIGHT_FRAME_TOPIC, FLIGHT_SEGMENTS_TOPIC

F = npt.NDArray[np.float64]
B = npt.NDArray[np.bool_]
O = npt.NDArray[np.object_]

SCENARIO = "pyrenees-low"
DIGEST = "9f2c4e7a1b3d5c68"
CORRIDOR = ("pyrenees-central", "0d4e8a1c7b2f6935")
DURATION_S = 60.0
HOLD_S = 3.0
TAPE_HZ = 30
STEP_HZ = 240
"""Budget steps per second: finer than the drawn frames, as a step is not a frame."""
BUDGET_AT_ORIGIN_US = 7_000_000_000
"""The budget clock's reading at the run's origin (`/budget/clock`)."""
HOLE_EPISODE = (34.0, 38.0)
"""Tape instants (s) of the planted hole episode."""
SEGMENTS: tuple[tuple[str, float, float], ...] = (
    ("hold", 0.0, 3.0), ("path", 3.0, 38.0), ("zoom", 38.0, 46.0), ("zoom", 46.0, 52.0), ("orbit", 52.0, DURATION_S))
"""The scenario's segments: kind, start and end on the tape (s). The first zoom climbs, the second falls."""
FINE_LEVEL = 15
FINE_DELAY = 3.0
AUX_PIXELS = 480 * 270
LEVELS = (10, 11, 12, 13, 14, 15, 16, 17)
TILES_PER_LEVEL = (16, 20, 30, 45, 70, 100, 130, 160)
"""Tiles wanted per level; each tile wants its mesh and one drape."""
LIST_KINDS = ("drawn", "blocker", "ancestor", "candidate")
LIST_P = (0.5, 0.3, 0.1, 0.1)
"""How a tile is listed in the need when it enters it: `present` (drawn or blocker) four times in five."""


@dataclass(frozen=True)
class Plan:
    version: str
    fine_delay: float = 1.0
    hole_episode: bool = False
    cancel_flicker: float = 1.0
    invalid_first_repetition_2: bool = False


BASELINE = Plan("v0.19.0-1a2b3c4d5e6f")
SLOW_FINE = Plan("v0.20.0-2b3c4d5e6f70", fine_delay=FINE_DELAY)
HOLEY = Plan("v0.21.0-3c4d5e6f7081", hole_episode=True, cancel_flicker=5.0, invalid_first_repetition_2=True)
VERSIONS = (BASELINE, SLOW_FINE, HOLEY)


def _obj(cond: B, a: object, b: object) -> O:
    """`np.where` over objects: strings or booleans where a column has a value, None where it has none."""
    return np.where(cond, np.asarray(a, dtype=object), np.asarray(b, dtype=object))


# The flight -------------------------------------------------------------------------------------------------------

def _bump(t: F) -> F:
    """The fast-and-low stretch of the flight, centred on tape 35 s."""
    return np.exp(-(((t - 35.0) / 3.5) ** 2))


def _agl_path(t: F) -> F:
    return (700.0 + 300.0 * np.cos(t / 9.0)) * (1.0 - 0.88 * _bump(t))


def ground_speed(t: F) -> F:
    """m/s over the ground track: still in the hold and the zooms, 20-70 m/s on the path with 170 m/s in the fast
    stretch, 40 m/s in the orbit."""
    path = 45.0 + 25.0 * np.sin(t / 6.0) + 130.0 * _bump(t)
    return np.where(t < HOLD_S, 0.0, np.where(t < 38.0, path, np.where(t < 52.0, 0.0, 40.0)))


def height_agl(t: F) -> F:
    """Metres above the terrain: 400-1000 m, 60 m at the fast stretch; a zoom out, then a zoom in to half."""
    a46 = float(_agl_path(np.array([46.0]))[0])
    return np.where(t < 46.0, _agl_path(t), np.where(t < 52.0, a46 * (1.0 - 0.5 * (t - 46.0) / 6.0), a46 * 0.5))


def flight_table() -> pd.DataFrame:
    """The flight as composed (`/flight/frame`, §3.4): one row per tape frame at `TAPE_HZ`."""
    t = np.arange(int(DURATION_S * TAPE_HZ)) / TAPE_HZ
    starts = np.array([s for _, s, _ in SEGMENTS])
    seg = np.searchsorted(starts, t, side="right") - 1
    kind = np.array([k for k, _, _ in SEGMENTS])[seg]
    speed, agl = ground_speed(t), height_agl(t)
    turn = np.where(kind == "orbit", 12.0, np.where(kind == "path", 3.0 * np.sin(t / 4.0), 0.0))
    dist = np.cumsum(speed) / TAPE_HZ
    ground = 1200.0 + 300.0 * np.sin(t / 20.0)
    out: pd.DataFrame = pd.DataFrame({
        "tape_frame": np.arange(t.size), "tape_s": t, "segment": seg, "segment_kind": kind,
        "lon_deg": 0.1 + dist * 1e-5, "lat_deg": 42.8, "height_m": ground + agl, "ground_m": ground, "agl_m": agl,
        "ground_speed_mps": speed, "vertical_speed_mps": np.gradient(agl, t),
        "heading_deg": 90.0 + np.cumsum(turn) / TAPE_HZ, "pitch_deg": -20.0, "turn_rate_dps": turn})
    return out


def _plain(v: Any) -> Any:
    """A numpy scalar as the Python value JSON writes."""
    return v.item() if isinstance(v, np.generic) else v


def flight_messages(flight: pd.DataFrame) -> tuple[Json, list[Json]]:
    """`/flight/segments` and the `/flight/frame` messages."""
    segments = []
    for i, (kind, start, end) in enumerate(SEGMENTS):
        rows = flight[flight["segment"] == i]
        segments.append({"index": i, "kind": kind, "first_frame": int(rows["tape_frame"].min()),
                         "frames": len(rows), "start_s": start, "end_s": end})
    head = {"version": 1, "period": f"1/{TAPE_HZ}", "frames": len(flight), "segments": segments}
    frames = [{"version": 1, **{str(k): _plain(v) for k, v in row.items()}} for row in flight.to_dict("records")]
    return head, frames


def _frames(rng: np.random.Generator) -> tuple[F, F]:
    """(wall_s, frame_s) of the drawn frames: 30 fps with jitter and the odd long frame."""
    n = int(DURATION_S * 40)
    d = (1 / 30) * rng.lognormal(0.0, 0.08, n) * np.where(rng.random(n) < 0.004, 4.0, 1.0)
    wall = np.concatenate([[0.0], np.cumsum(d)])[:-1]
    keep = wall < DURATION_S
    return wall[keep], d[keep]


# The raw topics the lifecycle is read from -------------------------------------------------------------------------

def _chain(rng: np.random.Generator, level: F, is_mesh: B, request_s: F) -> dict[str, F]:
    """The times of one attempt from its request (s): fetched, decoded, drawable, uploaded, drawn, exact."""
    n = level.size
    size = np.where(is_mesh, 25e3, 60e3) * rng.lognormal(0, 0.5, n)
    fetched = request_s + 0.04 * rng.lognormal(0, 0.5, n) + size / 6.25e6 * 4 * rng.lognormal(0, 0.3, n)
    decoded = fetched + (0.01 + 0.004 * (level - 10)) * rng.lognormal(0, 0.4, n)
    drawable = decoded + 0.035 * rng.lognormal(0, 0.5, n)
    uploaded = drawable + rng.uniform(0.01, 0.07, n)
    drawn = uploaded + rng.uniform(0.017, 0.05, n)
    exact = drawn + np.where(rng.random(n) < 0.85, 0.0, 0.2 * rng.lognormal(0, 0.8, n))
    return {"request": request_s, "fetched": fetched, "decoded": decoded, "drawable": drawable,
            "uploaded": uploaded, "drawn": drawn, "exact": exact, "bytes": np.round(size)}


_TIMES = ("request", "fetched", "decoded", "drawable", "uploaded", "drawn", "exact", "cancel", "evict")


@dataclass
class _Attempt:
    resource: str
    generation: int
    tile: int
    level: int
    request: float
    bytes: int
    fetched: float = np.nan
    decoded: float = np.nan
    drawable: float = np.nan
    uploaded: float = np.nan
    drawn: float = np.nan
    exact: float = np.nan
    cancel: float = np.nan
    cancel_reason: str = ""
    evict: float = np.nan


Stay = tuple[int, int, float, float, str]
"""A tile's stay in the need: tile, level, from s, to s, its `list`."""


def _step(t: float) -> int:
    return int(np.floor(t * STEP_HZ))


def _now(step: int) -> int:
    return BUDGET_AT_ORIGIN_US + round(step * 1e6 / STEP_HZ)


def _attempts(rng: np.random.Generator, plan: Plan) -> tuple[list[_Attempt], list[Stay]]:
    """The attempts, and each tile's stay in the need. A cancelled attempt is followed by a second generation of the
    same resource while its tile stays in the need: one wait. A tile in five hundred is never started."""
    level = np.repeat(LEVELS, TILES_PER_LEVEL).astype(np.float64)
    n = level.size
    tiles = [(int(lv) << 54) | (i << 27) | int(rng.integers(0, 1 << 20)) for i, lv in enumerate(level)]
    wanted = rng.uniform(0.2, DURATION_S - 0.5, n)
    listed = rng.choice(np.array(LIST_KINDS), n, p=np.array(LIST_P))
    never = rng.random(n) < 0.02
    ends = np.where(never, wanted + 1.0, wanted + 1.5)
    out: list[_Attempt] = []
    for is_mesh in (True, False):
        mesh = np.full(n, is_mesh)
        queue = 0.04 * (level - 9) * rng.lognormal(0, 0.6, n) * np.where(level >= FINE_LEVEL, plan.fine_delay, 1.0)
        first = _chain(rng, level, mesh, wanted + queue)
        u = rng.random(n)
        cancelled, evicted = u < 0.05, (u >= 0.05) & (u < 0.07)
        cancel_s = wanted + queue + rng.uniform(0.02, 0.3, n)
        reasons = rng.choice(np.array(["grace", "timeout", "preempted", "exchanged"]), n)
        retry = _chain(rng, level, mesh, cancel_s + 0.05)
        for i in np.flatnonzero(~never):
            tile, lv = tiles[i], int(level[i])
            name = f"mesh/{tile:016x}" if is_mesh else f"drape/{tile:016x}/0/{lv - 1}"
            final = _Attempt(name, 1, tile, lv, float(first["request"][i]), int(first["bytes"][i]))
            chain = first
            if cancelled[i]:
                final.cancel, final.cancel_reason = float(cancel_s[i]), str(reasons[i])
                out.append(final)
                final = _Attempt(name, 2, tile, lv, float(retry["request"][i]), int(retry["bytes"][i]))
                chain = retry
            for k in ("fetched", "decoded", "drawable", "uploaded", "drawn", "exact"):
                setattr(final, k, float(chain[k][i]))
            if evicted[i] and not cancelled[i]:
                final.uploaded = final.drawn = final.exact = np.nan
                final.evict = final.drawable + 2.0
            out.append(final)
            if np.isfinite(final.exact):
                ends[i] = max(ends[i], final.exact)
    for a in out:  # what falls past the end of the flight has not happened
        for k in _TIMES:
            if getattr(a, k) >= DURATION_S:
                setattr(a, k, np.nan)
    stays = [(tiles[i], int(level[i]), float(wanted[i]), float(min(ends[i], DURATION_S)), str(listed[i]))
             for i in range(n)]
    return out, stays


def _need(stays: Sequence[Stay]) -> list[Json]:
    """`/budget/need`, written at each step where a tile enters or leaves it (a step without one keeps the last)."""
    change: dict[int, list[tuple[bool, Stay]]] = {}
    for s in stays:
        change.setdefault(_step(s[2]), []).append((True, s))
        change.setdefault(_step(s[3]) + 1, []).append((False, s))
    inside: dict[int, Json] = {}
    out = []
    for step in sorted(change):
        for enters, (tile, level, _, _, kind) in change[step]:
            if enters:
                inside[tile] = {"tile": f"{tile:016x}", "class": "terrain_mesh", "level": level, "list": kind,
                                "present": kind in ("drawn", "blocker"),
                                "drapes": [{"layer": 0, "max_level": level - 1}]}
            else:
                inside.pop(tile, None)
        out.append({"version": 1, "frame": 0, "step": step, "now_us": _now(step),
                    "tiles": [inside[t] for t in sorted(inside)]})
    return out


def _budget_topics(attempts: Sequence[_Attempt], wall: F) -> dict[str, list[Json]]:
    """`/budget/decisions`, `/budget/events`, `/fetch/done`, `/fetch/cancels`, `/budget/draw`, `/budget/frame`."""
    steps: dict[int, dict[str, list[Json]]] = {}

    def at(t: float, key: str, row: Json) -> None:
        if np.isfinite(t):
            steps.setdefault(_step(t), {}).setdefault(key, []).append(row)

    for a in attempts:
        pair: Json = {"resource": a.resource, "generation": a.generation}
        at(a.request, "start", {**pair, "class": "terrain_mesh" if a.resource.startswith("mesh/") else "drape",
                                "source": "network"})
        at(a.fetched, "done", {**pair, "bytes": a.bytes})
        at(a.decoded, "events", {"kind": "loaded", **pair, "bytes": a.bytes})
        at(a.drawable, "events", {"kind": "drawable", **pair, "bytes": a.bytes})
        at(a.cancel, "cancel", {**pair, "reason": a.cancel_reason})
        at(a.evict, "evict", {"resource": a.resource, "reason": "out_of_view"})
    out: dict[str, list[Json]] = {DECISIONS: [], EVENTS: [], FETCH_DONE: [], FETCH_CANCELS: []}
    for step in sorted(steps):
        s, now = steps[step], _now(step)
        frame = max(int(np.searchsorted(wall, step / STEP_HZ, side="right")) - 1, 0)
        head: Json = {"version": 1, "frame": frame, "step": step, "now_us": now}
        cancels = s.get("cancel", [])
        if s.get("start") or cancels or s.get("evict"):
            by_reason: dict[str, int] = {}
            for c in cancels:
                by_reason[c["reason"]] = by_reason.get(c["reason"], 0) + 1
            out[DECISIONS].append({**head, "start": s.get("start", []),
                                   "cancel": [{k: c[k] for k in ("resource", "generation")} for c in cancels],
                                   "deliver": [], "compress": [], "evict": s.get("evict", []), "release": [],
                                   "cancels_by_reason": by_reason, "evictions_by_reason": {}})
        if s.get("events"):
            out[EVENTS].append({**head, "events": s["events"]})
        if s.get("done"):
            out[FETCH_DONE].append({"version": 1, "frame": frame, "done": [{**d, "now_us": now} for d in s["done"]]})
        if cancels:
            out[FETCH_CANCELS].append({"version": 1, "frame": frame,
                                       "cancels": [{"resource": c["resource"], "generation": c["generation"],
                                                    "now_us": now} for c in cancels]})
    out.update(_draws(attempts, wall))
    return out


def _draws(attempts: Sequence[_Attempt], wall: F) -> dict[str, list[Json]]:
    """The draw sets (written when they change) and the frames. An attempt is in the draw set from its first draw
    until 0.3 s after its first exact draw; a drape is drawn on its tile's mesh, so it waits for the mesh, and the
    mesh stays while its drape does. An item is `exact` once every attempt it holds is."""
    uploads: dict[int, list[Json]] = {}
    spans: dict[int, dict[bool, tuple[_Attempt, int, int]]] = {}
    for a in attempts:
        if np.isfinite(a.uploaded):
            i = int(np.searchsorted(wall, a.uploaded))
            if i < wall.size:
                uploads.setdefault(i, []).append({"resource": a.resource, "bytes": a.bytes})
        if np.isfinite(a.drawn):
            end = a.exact + 0.3 if np.isfinite(a.exact) else DURATION_S
            span = (a, int(np.searchsorted(wall, a.drawn)), min(int(np.searchsorted(wall, end)), wall.size))
            spans.setdefault(a.tile, {})[a.resource.startswith("mesh/")] = span
    by_frame: dict[int, list[_Attempt]] = {}
    for tile_spans in spans.values():
        mesh, drape = tile_spans.get(True), tile_spans.get(False)
        if mesh is None:
            continue
        shown = [(mesh[0], mesh[1], max(mesh[2], drape[2] if drape else 0))]
        if drape is not None:
            shown.append((drape[0], max(drape[1], mesh[1]), drape[2]))
        for a, first, last in shown:
            for i in range(first, last):
                by_frame.setdefault(i, []).append(a)
    draws: list[Json] = []
    frames: list[Json] = []
    last_items: list[Json] | None = None
    for i, t in enumerate(wall):
        step = _step(float(t))
        held: dict[int, list[_Attempt]] = {}
        for a in by_frame.get(i, ()):
            held.setdefault(a.tile, []).append(a)
        items: list[Json] = []
        for tile in sorted(held):
            exact = all(np.isfinite(a.exact) and a.exact <= t for a in held[tile])
            drapes = [{"layer": 0, "resource": a.resource, "level": a.level - 1, "need": a.level - 1}
                      for a in held[tile] if a.resource.startswith("drape/")]
            items.append({"index": len(items), "mesh": f"mesh/{tile:016x}", "role": "exact" if exact else "held",
                          "drapes": drapes})
        if items != last_items:
            draws.append({"version": 1, "frame": i, "step": step, "now_us": _now(step), "items": items, "fade_us": 0})
            last_items = items
        frames.append({"version": 1, "frame": i, "render_frame": i, "generation": step,
                       "uploaded": uploads.get(i, []), "deferred": 0, "deferred_encode": 0, "upload_wall_us": 0,
                       "eyes": [], "now_us": BUDGET_AT_ORIGIN_US + round(float(t) * 1e6)})
    return {DRAW: draws, FRAME: frames}


# Anomalies ----------------------------------------------------------------------------------------------------------

_GAPS: dict[str, tuple[tuple[int, ...], tuple[float, ...]]] = {
    "texture_change": ((-2, -1, 0, 1, 2), (0.05, 0.2, 0.15, 0.5, 0.1)),
    "vertex_change": ((-1, 0, 1, 2), (0.25, 0.1, 0.55, 0.1)),
}


def _size(rng: np.random.Generator, det: str, gap: int, after_cancel: bool) -> float:
    """Planted: a visible change grows with its level gap, is larger when a coarser level comes back, and is 1.6 times
    larger after a cancel."""
    if det == "texture_change":
        base, floor = (3.0 * (1 + 0.6 * gap) if gap > 0 else 9.0 * (1 - 0.5 * gap) if gap < 0 else 5.0), 2.0
    else:
        base, floor = (5.5 * (1 + 0.35 * gap) if gap > 0 else 16.0 * (1 - 0.4 * gap) if gap < 0 else 8.0), 4.0
    v = base * (1.6 if after_cancel else 1.0) * float(rng.lognormal(0, 0.3))
    return max(v, floor + float(rng.random()))


def _role(gap: int) -> str:
    return "exact" if gap > 0 else ("fallback" if gap < 0 else "held")


def _near_cancel(t: F, cancel_s: F) -> B:
    """True where the frame is within one second after a cancel."""
    j = np.searchsorted(cancel_s, t, side="right") - 1
    return np.where(j >= 0, (t - cancel_s[np.maximum(j, 0)]) < 1.0, False)


def _in_progress(lifecycle: pd.DataFrame, wall: F) -> tuple[F, F]:
    """Per frame, the longest wait in progress (s) and the count of waits in progress (§3.7, `download_delay`)."""
    w = waits(lifecycle)
    if not len(w):
        return np.zeros(wall.size), np.zeros(wall.size)
    start = w["wanted_us"].to_numpy(np.float64) / 1e6
    end = np.nan_to_num(w["first_exact_us"].to_numpy(np.float64) / 1e6, nan=np.inf)
    waiting = (start[None, :] <= wall[:, None]) & (wall[:, None] < end[None, :])
    longest = np.where(waiting, wall[:, None] - start[None, :], 0.0).max(axis=1)
    return longest, waiting.sum(axis=1).astype(np.float64)


def anomalies(rng: np.random.Generator, plan: Plan, noise: float, wall: F, frame_s: F, cancel_s: F,
              resources: list[str], flight: pd.DataFrame, lifecycle: pd.DataFrame) -> pd.DataFrame:
    """`/anomalies` as rows: the six pixel detectors, `holes` (their union, a pixel counted once) and
    `download_delay` (from the derived lifecycle)."""
    n = wall.size
    t = wall
    ft = flight["tape_s"].to_numpy(np.float64)
    speed = np.interp(t, ft, flight["ground_speed_mps"].to_numpy(np.float64))
    agl = np.interp(t, ft, flight["agl_m"].to_numpy(np.float64))
    starts = np.array([s for _, s, _ in SEGMENTS])
    seg = np.searchsorted(starts, t, side="right") - 1
    zoom_in = (t >= 46.0) & (t < 52.0)
    orbit = t >= 52.0
    base = {"frame": np.arange(n), "step": np.floor(t * STEP_HZ).astype(np.int64), "tape_s": t, "wall_s": wall,
            "frame_s": frame_s, "segment": seg, "ground_speed_mps": speed, "agl_m": agl}
    blocks: list[pd.DataFrame] = []
    nan = np.full(n, np.nan)
    nones = np.full(n, None, dtype=object)

    def block(det: str, pixels: F, events: F, magnitude: F, lf: F = nan, lt: F = nan, role: O = nones,
              ac: O = nones, worst: bool = True) -> None:
        pixels = np.minimum(np.round(pixels), AUX_PIXELS)
        has = events > 0
        blocks.append(pd.DataFrame({
            **base, "detector": det, "pixels": pixels, "fraction": pixels / AUX_PIXELS,
            "magnitude": np.where(has, magnitude, np.nan), "events": events,
            "worst_resource": _obj(has & worst, rng.choice(np.array(resources), n), None),
            "level_from": np.where(has, lf, np.nan), "level_to": np.where(has, lt, np.nan),
            "role_to": _obj(has, role, None), "after_cancel": _obj(has, ac, None)}))

    # holes: a small deficit that grows with speed and shrinks with height, more while zooming in and orbiting
    motion = np.where(zoom_in, 2.0, np.where(orbit, 1.5, 1.0))
    coarse = 0.003 * (speed / 100 + 0.2) * (300 / agl) ** 0.5 * rng.lognormal(0, 0.4, n) * noise * motion
    late = 0.002 * rng.lognormal(0, 0.5, n) * noise * (2.5 if plan.fine_delay > 1 else 1.0)
    missing = np.where(rng.random(n) < 0.01, 0.0005, 0.0)
    if plan.hole_episode:
        inside = (t >= HOLE_EPISODE[0]) & (t < HOLE_EPISODE[1])
        missing = np.where(inside, 0.06 + 0.06 * rng.random(n), missing)
    hole_events = np.zeros(n)
    for det, frac in (("hole_missing", missing), ("hole_coarse", coarse), ("hole_texture_late", late)):
        px = frac * AUX_PIXELS
        ev = np.where(px >= 1, 1 + rng.poisson(1.0, n), 0).astype(np.float64)
        hole_events += ev
        block(det, px, ev, np.ones(n))
    block("holes", np.minimum(1.0, missing + coarse + late) * AUX_PIXELS, hole_events, nan, worst=False)
    # flicker: a base rate, plus an excess in the second after a cancel that the plan multiplies
    near = _near_cancel(t, cancel_s)
    per_frame = frame_s / 60.0
    ev_base = rng.poisson(4.0 * noise * per_frame)
    ev_cancel = rng.poisson(8.0 * noise * plan.cancel_flicker * per_frame * near)
    ev = (ev_base + ev_cancel).astype(np.float64)
    lf, lt, ac, mag = nan.copy(), nan.copy(), nones.copy(), nan.copy()
    for i in np.flatnonzero(ev):
        gap = int(rng.choice([-1, 0, 1]))
        lf[i] = float(rng.integers(12, 17))
        lt[i] = max(lf[i] + gap, 0.0)
        ac[i] = bool(ev_cancel[i] > 0)
        mag[i] = 9.0 * float(rng.lognormal(0, 0.4)) * (1.3 if ac[i] else 1.0)
    role = np.array([_role(int(b - a)) if not np.isnan(a) else None for a, b in zip(lf, lt)], dtype=object)
    block("flicker", ev * rng.integers(20, 200, n), ev, mag, lf, lt, role, ac)
    # swaps: each event has a level gap, a cancel flag and a size; the row keeps the worst one
    for det, rate in (("texture_change", 18.0), ("vertex_change", 10.0)):
        gaps, probs = _GAPS[det]
        count = rng.poisson(rate * noise * per_frame)
        mag, lf, lt, ac = nan.copy(), nan.copy(), nan.copy(), nones.copy()
        for i in np.flatnonzero(count):
            best = (-1.0, 0, False)
            for _ in range(int(count[i])):
                gap = int(rng.choice(np.array(gaps), p=np.array(probs)))
                cancel = bool(rng.random() < (0.3 if near[i] else 0.05))
                size = _size(rng, det, gap, cancel)
                if size > best[0]:
                    best = (size, gap, cancel)
            lf[i] = float(rng.integers(12, 17))
            lt[i] = lf[i] + best[1]
            mag[i], ac[i] = best[0], best[2]
        role = np.array([_role(int(b - a)) if not np.isnan(a) else None for a, b in zip(lf, lt)], dtype=object)
        block(det, (count * rng.integers(10, 120, n)).astype(np.float64), count.astype(np.float64), mag, lf, lt, role,
              ac)
    longest, waiting = _in_progress(lifecycle, wall)
    block("download_delay", np.zeros(n), waiting, longest, worst=False)
    df: pd.DataFrame = pd.concat(blocks, ignore_index=True)
    df["_o"] = df["detector"].map({d: i for i, d in enumerate(DETECTORS)})
    out: pd.DataFrame = df.sort_values(["frame", "_o"], kind="stable").drop(columns="_o").reset_index(drop=True)
    return out


def anomaly_messages(an: pd.DataFrame) -> list[Json]:
    """`/anomalies` messages: each row as JSON, integers as integers and no value as null."""
    ints = {c.name for c in ANOMALIES if c.kind == "int"}
    out = []
    for row in an[[c.name for c in ANOMALIES]].to_dict("records"):
        msg: Json = {"version": 1}
        for k, v in row.items():
            v = _plain(v)
            if v is None or (isinstance(v, float) and np.isnan(v)):
                msg[str(k)] = None
            elif k in ints:
                msg[str(k)] = int(v)
            else:
                msg[str(k)] = v
        out.append(msg)
    return out


def summary(run_id: str, valid: bool, lc: pd.DataFrame, an: pd.DataFrame) -> dict[str, Any]:
    """The five figures and each detector's totals, computed from the rows exactly as §3.7 defines them."""
    def det(name: str) -> pd.DataFrame:
        d: pd.DataFrame = an[an["detector"] == name].reset_index(drop=True)
        return d

    fs = det("holes")["frame_s"].to_numpy(np.float64)
    dur = float(fs.sum())

    def seconds(f: F) -> float:
        return float((f * fs).sum())

    def p95(x: pd.Series) -> float:
        a = x.dropna().to_numpy(np.float64)
        return float(np.percentile(a, 95)) if a.size else 0.0

    fr = {d: det(d)["fraction"].to_numpy(np.float64) for d in DETECTORS}
    fl = det("flicker")
    fl_cancel = float(fl.loc[fl["after_cancel"].eq(True), "events"].sum())
    fl_all = float(fl["events"].sum())
    tx, vx = det("texture_change"), det("vertex_change")
    totals = {}
    for d in DETECTORS:
        rows = det(d)
        mags = rows["magnitude"].dropna()
        totals[d] = {"frames_flagged": int((rows["events"] > 0).sum()), "pixels": int(rows["pixels"].sum()),
                     "events": int(rows["events"].sum()), "magnitude_max": float(mags.max()) if len(mags) else None}
    return {
        "schema": 1, "run": run_id, "valid": valid,
        "detector_order": ["holes", "download_delay", "flicker", "texture_change", "vertex_change"],
        "holes": {"screen_seconds": seconds(fr["holes"]), "missing": seconds(fr["hole_missing"]),
                  "coarse": seconds(fr["hole_coarse"]), "texture_late": seconds(fr["hole_texture_late"]),
                  "share": seconds(fr["holes"]) / dur},
        "download_delay": download_delay_figure(lc),
        "flicker": {"per_minute": fl_all / (dur / 60), "id_events": int(fl_cancel),
                    "luma_events": int(fl_all - fl_cancel)},
        "texture_change": {"per_minute": float(tx["events"].sum()) / (dur / 60), "p95_delta_luma": p95(tx["magnitude"])},
        "vertex_change": {"per_minute": float(vx["events"].sum()) / (dur / 60), "p95_px": p95(vx["magnitude"])},
        "detectors": totals,
    }


# The session file -----------------------------------------------------------------------------------------------

SCHEMAS: dict[str, str] = {
    CLOCK: "tuile.BudgetClock", NEED: "tuile.BudgetNeed", EVENTS: "tuile.BudgetEvents",
    DECISIONS: "tuile.BudgetDecisions", DRAW: "tuile.BudgetDraw", FRAME: "tuile.BudgetFrame",
    FETCH_DONE: "tuile.FetchDone", FETCH_CANCELS: "tuile.FetchCancels",
    FLIGHT_SEGMENTS_TOPIC: "tuile.FlightSegments", FLIGHT_FRAME_TOPIC: "tuile.FlightFrame",
    ANOMALIES_TOPIC: "tuile.Anomaly",
}

Timed = tuple[int, Json]
"""A message and its log time (ns since the run's origin)."""


def write_session(topics: dict[str, list[Timed]], records: Sequence[tuple[str, Json]] = ()) -> bytes:
    """An MCAP file of JSON topics (`jsonschema` schemas, as the tape writes them), its messages in log-time order,
    then `records` as metadata records of `schema` and `json`, in the order given."""
    out = io.BytesIO()
    w = Writer(out, compression=CompressionType.ZSTD)
    w.start(profile="", library="bench-synth")
    channels = {}
    for topic in topics:
        schema = w.register_schema(SCHEMAS.get(topic, "tuile.Json"), "jsonschema", b'{"type":"object"}')
        channels[topic] = w.register_channel(topic, "json", schema)
    merged = sorted((t, order, seq) for order, msgs in enumerate(topics.values()) for seq, (t, _) in enumerate(msgs))
    listed = list(topics.items())
    for t, order, seq in merged:
        topic, msgs = listed[order]
        w.add_message(channels[topic], log_time=t, data=json.dumps(msgs[seq][1], separators=(",", ":")).encode(),
                      publish_time=t, sequence=seq)
    for name, doc in records:
        w.add_metadata(name, {"schema": RECORD_SCHEMA, "json": json.dumps(doc, separators=(",", ":"))})
    w.finish()  # type: ignore[no-untyped-call]
    return out.getvalue()


def _sha(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def _log_ns(m: Json) -> int:
    """A budget or fetch message's log time: its `now_us` (a fetch message's: its first entry's) on the run's clock."""
    now = m.get("now_us")
    if now is None:
        entries = m.get("done") or m.get("cancels") or [{"now_us": BUDGET_AT_ORIGIN_US}]
        now = entries[0]["now_us"]
    return (int(now) - BUDGET_AT_ORIGIN_US) * 1000


def raw_topics(rng: np.random.Generator, plan: Plan, wall: F) -> dict[str, list[Timed]]:
    """What the run itself records and the lab reads: the budget and fetch topics, and the flight."""
    attempts, stays = _attempts(rng, plan)
    out: dict[str, list[Timed]] = {CLOCK: [(0, {"version": 1, "unit": "us", "budget_us": BUDGET_AT_ORIGIN_US,
                                                "wall_us": 0, "budget_us_at_origin": BUDGET_AT_ORIGIN_US})]}
    for topic, msgs in {NEED: _need(stays), **_budget_topics(attempts, wall)}.items():
        out[topic] = [(_log_ns(m), m) for m in msgs]
    head, frames = flight_messages(flight_table())
    out[FLIGHT_SEGMENTS_TOPIC] = [(0, head)]
    out[FLIGHT_FRAME_TOPIC] = [(0, f) for f in frames]
    return out


def _manifest(plan: Plan, run_id: str, repetition: int, stamp: str, invalid: bool, frames: int,
              recorded: bytes) -> Json:
    started = f"2026-12-01T{stamp[9:11]}:{stamp[11:13]}:{stamp[13:15]}Z"
    return {
        "schema": 1, "scenario": {"name": SCENARIO, "digest": DIGEST},
        "corridor": {"name": CORRIDOR[0], "digest": CORRIDOR[1]},
        "engine": {"version": plan.version, "commit": plan.version.split("-")[1] * 3 + "00000000",
                   "image": "sha256:" + _sha(plan.version.encode())},
        "run": {"id": run_id, "repetition": repetition, "started_utc": started, "ended_utc": started},
        "host": {"gpu": "Synthetic GPU 24GB", "driver": "synthetic-1.0", "backend": "vulkan", "cpus": 8,
                 "memory_bytes": 32 << 30},
        "render": {"viewport": [1920, 1080], "refresh_hz": 60.0, "pace": "wall", "wall_period_s": 1 / 30,
                   "scene_instant_utc": "2026-06-21T10:00:00Z"},
        "capture": {"codec": "h264", "qp": 20, "gop": 30, "b_frames": 0, "readback_slots": 4, "aux_divisor": 4,
                    "depth_steps_per_octave": 2048},
        "network": {"profile": "fibre", "digest": "0123456789abcdef", "seed": 1},
        "sources": [{"role": "terrain", "source": "synthetic", "licence": "none", "attribution": "synthetic",
                     "archive": "terrain.pmtiles", "sha256": "0" * 64}],
        "counts": {"frames_drawn": frames, "frames_captured": frames, "aux_frames": frames,
                   "frames_refused": 3 if invalid else 0, "frames_lost": 0, "readback_slots_start": 2,
                   "readback_slots": 4 if invalid else 2, "readback_high_water": 4 if invalid else 2,
                   "readback_bytes": 0, "readback_bytes_max": 1 << 28, "requests": 2 * frames,
                   "requests_outside_coverage": 0, "capture_render_us_max": 300},
        "validity": {"valid": not invalid, "reasons": ["readback_full"] if invalid else [], "unevaluated": []},
        "checker": {"version": plan.version, "options": {"min_level_deficit": 1, "luma_noise": 2.0, "vertex_px": 4.0}},
        "session": {"sha256": _sha(recorded)},
    }


def write_run(root: Path, plan: Plan, repetition: int, seed: int, stamp: str, invalid: bool = False,
              finished: bool = True) -> str:
    """Write one run's `session.mcap` and return its run id. An unfinished run's session holds what the run recorded
    and none of the checker's topics and records."""
    rng = np.random.default_rng([seed, int(_sha(plan.version.encode())[:6], 16), repetition, int(invalid)])
    run_id = f"{stamp}-r{repetition}-{rng.integers(0, 1 << 24):06x}"
    d = root / "runs" / SCENARIO / DIGEST / plan.version / run_id
    d.mkdir(parents=True)
    noise = float(rng.lognormal(0, 0.08)) * (10.0 if invalid else 1.0)
    wall, frame_s = _frames(rng)
    topics = raw_topics(rng, plan, wall)
    recorded = write_session(topics)
    if not finished:
        (d / "session.mcap").write_bytes(recorded)
        return run_id
    lc = derive({t: [m for _, m in msgs] for t, msgs in topics.items()})
    cancels = np.sort(lc["cancelled_us"].dropna().to_numpy(np.float64) / 1e6)
    resources = [r for r in lc["resource"] if r.startswith("mesh/")][:200]
    an = anomalies(rng, plan, noise, wall, frame_s, cancels, resources, flight_table(), lc)
    topics[ANOMALIES_TOPIC] = [(round(float(w) * 1e9), m) for w, m in zip(an["wall_s"], anomaly_messages(an))]
    records = [(SUMMARY_RECORD, summary(run_id, not invalid, lc, an)),
               (MANIFEST_RECORD, _manifest(plan, run_id, repetition, stamp, invalid, int(wall.size), recorded))]
    (d / "session.mcap").write_bytes(write_session(topics, records))
    return run_id


def generate_store(root: str | Path, seed: int = 0, versions: tuple[Plan, ...] = VERSIONS,
                   repetitions: int = 3) -> Path:
    """Write the synthetic store under ``root`` (must not exist yet) and return it."""
    root = Path(root)
    if root.exists():
        raise FileExistsError(f"{root} exists: nothing is overwritten")
    stamp_n = 0
    for plan in versions:
        for rep in range(1, repetitions + 1):
            if plan.invalid_first_repetition_2 and rep == 2:
                stamp_n += 1
                write_run(root, plan, rep, seed, f"20261201T10{stamp_n:02d}00Z", invalid=True)
            stamp_n += 1
            write_run(root, plan, rep, seed, f"20261201T10{stamp_n:02d}00Z")
    if SLOW_FINE in versions:
        write_run(root, SLOW_FINE, repetitions, seed, "20261201T190000Z", finished=False)
    return root
