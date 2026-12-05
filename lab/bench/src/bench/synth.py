# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""A generator of synthetic runs, laid out as §3.2 says. TEST SUPPORT AND NOTEBOOK SUPPORT ONLY.

No run of the bench exists yet. These runs are invented, deterministic from a seed, and carry KNOWN planted effects so
that each notebook has something true to show. Nothing here describes the real engine: the numbers say nothing about
it, and no conclusion may be drawn from them. When a real store exists the notebooks read it instead.

Three engine versions fly one scenario (hold, path, zoom out, zoom in, orbit), three valid repetitions each:

- ``BASELINE``: nothing planted.
- ``SLOW_FINE``: the budget queue is ``FINE_DELAY`` times longer for tiles of level ``FINE_LEVEL`` and finer, so the
  download delay grows with depth (waterfall); the texture-late holes grow with it.
- ``HOLEY``: a hole episode over tape instants ``HOLE_EPISODE``, where the flight is fast and low (deficit along the
  trajectory), and five times more flicker after a cancel (anatomy of swaps).

For every version the screen is more often wrong while zooming in and orbiting, and the size of a visible change grows
with the level gap, most when a coarser level comes back, and more after a cancel.

The last version also has one invalid repetition (``readback_full``, figures inflated tenfold so that counting it would
show) and its replacement; ``SLOW_FINE`` has one unfinished directory (no ``manifest.json``). The scenario's
``flight.parquet`` is written beside nothing else: the scenario's other files are not generated.
"""

from __future__ import annotations

import hashlib
import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np
import numpy.typing as npt
import pandas as pd
import pyarrow.parquet as pq

from .analysis import download_delay_figure, waits
from .tables import ANOMALIES, DETECTORS, FLIGHT, LIFECYCLE, table_from_frame

F = npt.NDArray[np.float64]
B = npt.NDArray[np.bool_]
I64 = npt.NDArray[np.int64]
O = npt.NDArray[np.object_]
Attempt = dict[str, F]

SCENARIO = "pyrenees-low"
DIGEST = "9f2c4e7a1b3d5c68"
CORRIDOR = ("pyrenees-central", "0d4e8a1c7b2f6935")
DURATION_S = 60.0
HOLD_S = 3.0
HOLE_EPISODE = (34.0, 38.0)
"""Tape instants (s) of the planted hole episode."""
SEGMENTS: tuple[tuple[str, float, float], ...] = (
    ("hold", 0.0, 3.0), ("path", 3.0, 38.0), ("zoom", 38.0, 46.0), ("zoom", 46.0, 52.0), ("orbit", 52.0, DURATION_S))
"""The scenario's segments: kind, start and end on the tape (s). The first zoom climbs, the second falls."""
FINE_LEVEL = 15
FINE_DELAY = 3.0
AUX_PIXELS = 480 * 270
LEVELS = (10, 11, 12, 13, 14, 15, 16, 17)
TILES_PER_LEVEL = (30, 40, 60, 90, 140, 200, 260, 320)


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
    """The composer's `flight.parquet` (§3.8): one row per tape frame at 30 Hz."""
    t = np.arange(int(DURATION_S * 30)) / 30.0
    starts = np.array([s for _, s, _ in SEGMENTS])
    seg = np.searchsorted(starts, t, side="right") - 1
    kind = np.array([k for k, _, _ in SEGMENTS])[seg]
    speed, agl = ground_speed(t), height_agl(t)
    turn = np.where(kind == "orbit", 12.0, np.where(kind == "path", 3.0 * np.sin(t / 4.0), 0.0))
    dist = np.cumsum(speed) / 30.0
    ground = 1200.0 + 300.0 * np.sin(t / 20.0)
    out: pd.DataFrame = pd.DataFrame({
        "tape_frame": np.arange(t.size), "tape_s": t, "segment": seg, "segment_kind": kind,
        "lon_deg": 0.1 + dist * 1e-5, "lat_deg": 42.8, "height_m": ground + agl, "ground_m": ground, "agl_m": agl,
        "ground_speed_mps": speed, "vertical_speed_mps": np.gradient(agl, t), "heading_deg": 90.0 + np.cumsum(turn) / 30.0,
        "pitch_deg": -20.0, "turn_rate_dps": turn})
    return out


def _frames(rng: np.random.Generator) -> tuple[F, F]:
    """(wall_s, frame_s): 30 fps with jitter and the odd long frame."""
    n = int(DURATION_S * 40)
    d = (1 / 30) * rng.lognormal(0.0, 0.08, n) * np.where(rng.random(n) < 0.004, 4.0, 1.0)
    wall = np.concatenate([[0.0], np.cumsum(d)])[:-1]
    keep = wall < DURATION_S
    return wall[keep], d[keep]


# Lifecycle ----------------------------------------------------------------------------------------------------------

def _attempt(rng: np.random.Generator, level: F, is_mesh: B, request_s: F) -> Attempt:
    """The chain of one attempt from its request: first byte, fetched, decoded, drawable, uploaded, drawn, exact (s)."""
    n = level.size
    size = np.where(is_mesh, 25e3, 60e3) * rng.lognormal(0, 0.5, n)
    first_byte = request_s + 0.04 * rng.lognormal(0, 0.5, n)
    fetched = first_byte + size / 6.25e6 * 4 * rng.lognormal(0, 0.3, n)
    decoded = fetched + (0.01 + 0.004 * (level - 10)) * rng.lognormal(0, 0.4, n)
    drawable = decoded + 0.035 * rng.lognormal(0, 0.5, n)
    uploaded = drawable + rng.uniform(0.01, 0.07, n)
    drawn = uploaded + rng.uniform(0.017, 0.05, n)
    exact_now = rng.random(n) < 0.85
    exact = drawn + np.where(exact_now, 0.0, 0.2 * rng.lognormal(0, 0.8, n))
    return {"first_byte": first_byte, "fetched": fetched, "decoded": decoded, "drawable": drawable,
            "uploaded": uploaded, "drawn": drawn, "exact": exact, "exact_now": exact_now.astype(np.float64),
            "bytes": size}


def _us(seconds: F) -> F:
    return np.round(seconds * 1e6)


def _rows(rng: np.random.Generator, a: Attempt, gen: int, wanted: F, request: F, can: B, never: B, evict: B,
          lvl: F, mesh: B, rows: I64, cancel_s: F, reasons: npt.NDArray[np.str_]) -> pd.DataFrame:
    m = rows.size
    kind = np.where(mesh, "mesh", "drape")
    tile = ((lvl.astype(np.uint64) << np.uint64(54)) | (rows.astype(np.uint64) << np.uint64(27))
            | rng.integers(0, 1 << 20, m).astype(np.uint64))
    img = np.where(mesh, np.nan, lvl - 1)
    res = [f"mesh/{int(t):016x}" if k == "mesh" else f"drape/{int(t):016x}/0/{int(il)}"
           for t, k, il in zip(tile, kind, img)]
    end_us = DURATION_S * 1e6
    d = {name: _us(v) for name, v in a.items() if name not in ("exact_now", "bytes")}
    for v in d.values():  # a time past the end of the flight is a thing not yet happened
        v[v > end_us] = np.nan
    for k in ("first_byte", "fetched", "decoded", "drawable", "uploaded", "drawn", "exact"):
        d[k] = np.where(can | never, np.nan, d[k])
    for k in ("uploaded", "drawn", "exact"):
        d[k] = np.where(evict, np.nan, d[k])
    drawn_ok = ~np.isnan(d["exact"])
    requested = np.where(never, np.nan, _us(request))
    requested[requested > end_us] = np.nan
    outcome = np.where(can, "cancelled", np.where(drawn_ok, "drawn", np.where(evict & ~np.isnan(d["drawable"]),
                       "evicted_undrawn", "pending_at_end")))
    landed = np.where(can, np.round(a["bytes"] * rng.uniform(0.05, 0.9, m)), np.nan)
    out: pd.DataFrame = pd.DataFrame({
        "resource": res, "kind": kind, "class": np.where(mesh, "terrain_mesh", "drape"), "tile": tile,
        "tile_level": lvl, "layer": np.where(mesh, np.nan, 0.0), "imagery_level": img,
        "generation": np.where(never, np.nan, float(gen)),
        "list_first": np.where(lvl >= 15, np.where(mesh, "drawn", "blocker"), np.where(mesh, "ancestor", "candidate")),
        "present_first": rng.random(m) < 0.8, "wanted_us": _us(wanted), "requested_us": requested,
        "source": ["network" if not np.isnan(r) else None for r in requested],
        "first_byte_us": d["first_byte"], "fetched_us": d["fetched"], "decoded_us": d["decoded"],
        "drawable_us": d["drawable"], "uploaded_us": d["uploaded"], "first_drawn_us": d["drawn"],
        "first_drawn_frame": np.round(d["drawn"] / 1e6 * 30),
        "first_drawn_role": [None if np.isnan(x) else ("exact" if e > 0 else "held") for x, e in zip(d["drawn"], a["exact_now"])],
        "first_exact_us": d["exact"], "replaced_us": np.nan,
        "evicted_us": np.where(evict, d["drawable"] + 2e6, np.nan),
        "cancelled_us": np.where(can, _us(cancel_s), np.nan),
        "cancel_reason": [str(r) if c else None for r, c in zip(reasons, can)],
        "bytes": np.round(a["bytes"]), "bytes_landed": landed, "outcome": outcome,
    })
    return out


def lifecycle(rng: np.random.Generator, plan: Plan) -> pd.DataFrame:
    """One row per (resource, generation), with the queue stretched at the fine levels for a slow version. A cancelled
    attempt is followed by a second generation of the same resource, wanted at the same instant."""
    level = np.repeat(LEVELS, TILES_PER_LEVEL).astype(np.float64)
    n = level.size
    idx = np.arange(n)
    is_mesh = rng.random(n) < 0.5
    wanted = rng.uniform(0.2, DURATION_S - 0.5, n)
    queue = 0.04 * (level - 9) * rng.lognormal(0, 0.6, n) * np.where(level >= FINE_LEVEL, plan.fine_delay, 1.0)
    a = _attempt(rng, level, is_mesh, wanted + queue)
    u = rng.random(n)
    cancelled = u < 0.05
    never_requested = (u >= 0.05) & (u < 0.07)
    evicted_undrawn = (u >= 0.07) & (u < 0.09)
    cancel_s = wanted + queue + rng.uniform(0.02, 0.3, n)
    reasons = rng.choice(np.array(["grace", "timeout", "preempted", "exchanged"]), n)
    first = _rows(rng, a, 1, wanted, wanted + queue, cancelled, never_requested, evicted_undrawn, level, is_mesh, idx,
                  cancel_s, reasons)
    ci = np.flatnonzero(cancelled)
    retry_a = _attempt(rng, level[ci], is_mesh[ci], cancel_s[ci] + 0.05)
    no = np.zeros(ci.size, dtype=bool)
    retry = _rows(rng, retry_a, 2, wanted[ci], cancel_s[ci] + 0.05, no, no, no, level[ci], is_mesh[ci], idx[ci],
                  cancel_s[ci], reasons[ci])
    for col in ("present_first", "resource", "tile", "imagery_level"):
        retry[col] = first[col].to_numpy()[ci]
    out: pd.DataFrame = pd.concat([first, retry], ignore_index=True)
    return out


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


def anomalies(rng: np.random.Generator, plan: Plan, noise: float, wall: F, frame_s: F, cancel_s: F,
              resources: list[str], flight: pd.DataFrame) -> pd.DataFrame:
    n = wall.size
    t = wall
    ft = flight["tape_s"].to_numpy(np.float64)
    speed = np.interp(t, ft, flight["ground_speed_mps"].to_numpy(np.float64))
    agl = np.interp(t, ft, flight["agl_m"].to_numpy(np.float64))
    starts = np.array([s for _, s, _ in SEGMENTS])
    seg = np.searchsorted(starts, t, side="right") - 1
    zoom_in = (t >= 46.0) & (t < 52.0)
    orbit = t >= 52.0
    base = {"frame": np.arange(n), "tape_s": t, "wall_s": wall, "frame_s": frame_s, "segment": seg,
            "ground_speed_mps": speed, "agl_m": agl}
    blocks: list[pd.DataFrame] = []
    nan = np.full(n, np.nan)
    nones = np.full(n, None, dtype=object)

    def block(det: str, pixels: F, events: F, magnitude: F, lf: F = nan, lt: F = nan, role: O = nones,
              ac: O = nones) -> None:
        pixels = np.minimum(np.round(pixels), AUX_PIXELS)
        has = events > 0
        blocks.append(pd.DataFrame({
            **base, "detector": det, "pixels": pixels, "fraction": pixels / AUX_PIXELS,
            "magnitude": np.where(has, magnitude, np.nan), "events": events,
            "worst_resource": _obj(has, rng.choice(np.array(resources), n), None),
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
    for det, frac in (("hole_missing", missing), ("hole_coarse", coarse), ("hole_texture_late", late)):
        px = frac * AUX_PIXELS
        block(det, px, np.where(px >= 1, 1 + rng.poisson(1.0, n), 0).astype(np.float64), np.ones(n))
    # flicker: a base rate, plus an excess in the second after a cancel that the plan multiplies
    near = _near_cancel(t, cancel_s)
    per_frame = frame_s / 60.0
    ev_base = rng.poisson(4.0 * noise * per_frame)
    ev_cancel = rng.poisson(8.0 * noise * plan.cancel_flicker * per_frame * near)
    ev = (ev_base + ev_cancel).astype(np.float64)
    lf, lt, ac, mag = nan.copy(), nan.copy(), nones.copy(), nan.copy()
    for i in np.flatnonzero(ev):
        gap = int(rng.choice([-1, 0, 1]))
        lf[i] = float(rng.integers(12, 17)); lt[i] = max(lf[i] + gap, 0.0)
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
            lf[i] = float(rng.integers(12, 17)); lt[i] = lf[i] + best[1]
            mag[i], ac[i] = best[0], best[2]
        role = np.array([_role(int(b - a)) if not np.isnan(a) else None for a, b in zip(lf, lt)], dtype=object)
        block(det, (count * rng.integers(10, 120, n)).astype(np.float64), count.astype(np.float64), mag, lf, lt, role, ac)
    df: pd.DataFrame = pd.concat(blocks, ignore_index=True)
    df["_o"] = df["detector"].map({d: i for i, d in enumerate(DETECTORS)})
    out: pd.DataFrame = df.sort_values(["frame", "_o"], kind="stable").drop(columns="_o").reset_index(drop=True)
    return out


def summary_and_timeline(run_id: str, valid: bool, lc: pd.DataFrame, an: pd.DataFrame) -> tuple[dict[str, Any], dict[str, Any]]:
    """The five figures and the timeline, computed from the rows exactly as §3.7 defines them."""
    frames = an[an["detector"] == "hole_missing"].reset_index(drop=True)
    fs = frames["frame_s"].to_numpy(np.float64)
    dur = float(fs.sum())

    def det(name: str) -> pd.DataFrame:
        d: pd.DataFrame = an[an["detector"] == name].reset_index(drop=True)
        return d

    def seconds(f: F) -> float:
        return float((f * fs).sum())

    def p95(x: pd.Series) -> float:
        a = x.dropna().to_numpy(np.float64)
        return float(np.percentile(a, 95)) if a.size else 0.0

    fr = {d: det(d)["fraction"].to_numpy(np.float64) for d in DETECTORS}
    holes_fraction = np.minimum(1.0, fr["hole_missing"] + fr["hole_coarse"] + fr["hole_texture_late"])
    fl = det("flicker")
    fl_cancel = float(fl.loc[fl["after_cancel"] == True, "events"].sum())
    fl_all = float(fl["events"].sum())
    tx, vx = det("texture_change"), det("vertex_change")
    summary = {
        "schema": 1, "run": run_id, "valid": valid,
        "holes": {"screen_seconds": seconds(holes_fraction), "missing": seconds(fr["hole_missing"]),
                  "coarse": seconds(fr["hole_coarse"]), "texture_late": seconds(fr["hole_texture_late"]),
                  "share": seconds(holes_fraction) / dur},
        "download_delay": download_delay_figure(lc),
        "flicker": {"per_minute": fl_all / (dur / 60), "id_events": int(fl_cancel), "luma_events": int(fl_all - fl_cancel)},
        "texture_change": {"per_minute": float(tx["events"].sum()) / (dur / 60), "p95_delta_luma": p95(tx["magnitude"])},
        "vertex_change": {"per_minute": float(vx["events"].sum()) / (dur / 60), "p95_px": p95(vx["magnitude"])},
    }
    wall = frames["wall_s"].to_numpy(np.float64)
    w = waits(lc)
    start = w["wanted_us"].to_numpy(np.float64) / 1e6
    end = np.where(w["first_exact_us"].isna(), np.inf, w["first_exact_us"].to_numpy(np.float64) / 1e6)
    waiting = (start[None, :] <= wall[:, None]) & (wall[:, None] < end[None, :])
    longest = np.where(waiting, wall[:, None] - start[None, :], 0.0).max(axis=1)
    timeline = {
        "schema": 1, "run": run_id, "scenario": {"name": SCENARIO, "digest": DIGEST}, "valid": valid,
        "reasons": [], "pace": "wall", "wall_period_s": 1 / 30, "tape_period": "1/30", "frames": int(wall.size),
        "tape_s": frames["tape_s"].tolist(), "wall_s": wall.tolist(), "frame_s": fs.tolist(),
        "segments": [{"kind": k, "start_s": s, "end_s": e} for k, s, e in SEGMENTS],
        "ground_speed_mps": frames["ground_speed_mps"].tolist(), "agl_m": frames["agl_m"].tolist(),
        "detector_order": ["holes", "download_delay", "flicker", "texture_change", "vertex_change"],
        "detectors": {d: {"pixels": det(d)["pixels"].tolist(), "fraction": det(d)["fraction"].tolist(),
                          "magnitude": [None if np.isnan(m) else m for m in det(d)["magnitude"]],
                          "events": det(d)["events"].tolist()} for d in DETECTORS},
        "holes_fraction": holes_fraction.tolist(), "download_delay_s": longest.tolist(),
        "download_waiting": waiting.sum(axis=1).tolist(),
    }
    return summary, timeline


def _sha(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def write_run(root: Path, plan: Plan, repetition: int, seed: int, stamp: str, invalid: bool = False) -> str:
    """Write one run directory, ``manifest.json`` last, and return its run id."""
    rng = np.random.default_rng([seed, int(_sha(plan.version.encode())[:6], 16), repetition, int(invalid)])
    run_id = f"{stamp}-r{repetition}-{rng.integers(0, 1 << 24):06x}"
    d = root / "runs" / SCENARIO / DIGEST / plan.version / run_id
    d.mkdir(parents=True)
    noise = float(rng.lognormal(0, 0.08)) * (10.0 if invalid else 1.0)
    wall, frame_s = _frames(rng)
    lc = lifecycle(rng, plan)
    cancels = np.sort(lc["cancelled_us"].dropna().to_numpy(np.float64) / 1e6)
    resources = [r for r in lc["resource"] if r.startswith("mesh/")][:200]
    an = anomalies(rng, plan, noise, wall, frame_s, cancels, resources, flight_table())
    summary, timeline = summary_and_timeline(run_id, not invalid, lc, an)
    timeline["reasons"] = ["readback_full"] if invalid else []
    pq.write_table(table_from_frame(lc, LIFECYCLE), d / "lifecycle.parquet")
    pq.write_table(table_from_frame(an, ANOMALIES), d / "anomalies.parquet")
    (d / "summary.json").write_text(json.dumps(summary, indent=1))
    (d / "timeline.json").write_text(json.dumps(timeline))
    for name in ("session.mcap", "aux.mcap", "frames.mp4"):
        (d / name).write_bytes(b"synthetic placeholder: not a real " + name.encode())
    files = {p.name: {"bytes": p.stat().st_size, "sha256": _sha(p.read_bytes())} for p in sorted(d.iterdir())}
    n = int(wall.size)
    manifest = {
        "schema": 1, "scenario": {"name": SCENARIO, "digest": DIGEST},
        "corridor": {"name": CORRIDOR[0], "digest": CORRIDOR[1]},
        "engine": {"version": plan.version, "commit": plan.version.split("-")[1] * 3 + "00000000",
                   "image": "sha256:" + _sha(plan.version.encode())},
        "run": {"id": run_id, "repetition": repetition, "started_utc": f"2026-12-01T{stamp[9:11]}:{stamp[11:13]}:{stamp[13:15]}Z",
                "ended_utc": f"2026-12-01T{stamp[9:11]}:{stamp[11:13]}:{stamp[13:15]}Z"},
        "host": {"gpu": "Synthetic GPU 24GB", "driver": "synthetic-1.0", "backend": "vulkan", "cpus": 8,
                 "memory_bytes": 32 << 30},
        "render": {"viewport": [1920, 1080], "refresh_hz": 60.0, "pace": "wall", "wall_period_s": 1 / 30,
                   "scene_instant_utc": "2026-06-21T10:00:00Z"},
        "capture": {"codec": "h264", "qp": 20, "gop": 30, "b_frames": 0, "readback_slots": 4, "aux_divisor": 4,
                    "depth_steps_per_octave": 2048},
        "network": {"profile": "fibre", "digest": "0123456789abcdef", "seed": 1},
        "sources": [{"role": "terrain", "source": "synthetic", "licence": "none", "attribution": "synthetic",
                     "archive": "terrain.pmtiles", "sha256": "0" * 64}],
        "counts": {"frames_drawn": n, "frames_captured": n, "aux_frames": n, "readback_high_water": 4 if invalid else 2,
                   "capture_render_us_max": 300},
        "validity": {"valid": not invalid, "reasons": ["readback_full"] if invalid else []},
        "checker": {"version": plan.version, "options": {"min_level_deficit": 1, "luma_noise": 2.0, "vertex_px": 4.0}},
        "files": files,
    }
    (d / "manifest.json").write_text(json.dumps(manifest, indent=1))
    return run_id


def generate_store(root: str | Path, seed: int = 0, versions: tuple[Plan, ...] = VERSIONS,
                   repetitions: int = 3) -> Path:
    """Write the synthetic store under ``root`` (must not exist yet) and return it."""
    root = Path(root)
    if root.exists():
        raise FileExistsError(f"{root} exists: nothing is overwritten")
    flight = root / "scenarios" / SCENARIO / DIGEST / "flight.parquet"
    flight.parent.mkdir(parents=True)
    pq.write_table(table_from_frame(flight_table(), FLIGHT), flight)
    stamp_n = 0
    for plan in versions:
        for rep in range(1, repetitions + 1):
            if plan.invalid_first_repetition_2 and rep == 2:
                stamp_n += 1
                write_run(root, plan, rep, seed, f"20261201T10{stamp_n:02d}00Z", invalid=True)
            stamp_n += 1
            write_run(root, plan, rep, seed, f"20261201T10{stamp_n:02d}00Z")
    unfinished = root / "runs" / SCENARIO / DIGEST / SLOW_FINE.version / "20261201T190000Z-r3-abcdef"
    unfinished.mkdir(parents=True)
    (unfinished / "session.mcap").write_bytes(b"synthetic placeholder: a run that never finished")
    return root
