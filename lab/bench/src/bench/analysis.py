# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""What the three notebooks compute, kept out of them so that it is typed and tested.

Everything takes the tables of VALID runs, grouped by engine version; an invalid run never reaches here (§6). The
tables are read from each run's one file, `session.mcap`: the lifecycle derived from its raw topics (§3.6), the
anomalies from `/anomalies` and the flight from `/flight/*` (§3.4, §3.7)."""

from __future__ import annotations

import warnings
from collections.abc import Mapping, Sequence
from typing import Literal

import numpy as np
import numpy.typing as npt
import pandas as pd

from .align import align, take
from .lifecycle import read_lifecycle
from .store import Run
from .tables import Flight, read_anomalies, read_flight

F = npt.NDArray[np.float64]

MILESTONES: tuple[tuple[str, str], ...] = (
    ("wanted", "wanted_us"), ("started", "requested_us"), ("loaded", "decoded_us"),
    ("drawable", "drawable_us"), ("uploaded", "uploaded_us"), ("first exact", "first_exact_us"),
)
"""The lifecycle waterfall: label and the lifecycle column that stamps it."""


def lifecycles(runs: Sequence[Run]) -> list[pd.DataFrame]:
    return [read_lifecycle(r.session()) for r in runs]


def _f(df: pd.DataFrame, col: str) -> F:
    return df[col].astype("float64").to_numpy(np.float64)


def _pct(a: F, q: float) -> float:
    return float(np.percentile(a, q)) if a.size else 0.0


# 1. The waits (§3.7, download delay) and the waterfall ------------------------------------------------------------

def waits(lifecycle: pd.DataFrame, present_only: bool = True) -> pd.DataFrame:
    """One row per `(resource, wanted_us)`: a cancelled attempt followed by another is ONE wait (§3.7).

    Columns: `resource`, `wanted_us`, `tile_level`, `started_us` (the earliest request of the pair), `first_exact_us`
    (the earliest among the pair's rows, NaN when none), the milestones `decoded_us`, `drawable_us`, `uploaded_us` of
    the attempt that was drawn exact first (of the first row when none was), and `wait_s` (NaN when never drawn).
    Only rows whose `present_first` is true count, unless `present_only` is false."""
    df = lifecycle[lifecycle["present_first"]] if present_only else lifecycle
    df = df.assign(
        _fx=_f(df, "first_exact_us"), _req=_f(df, "requested_us"), _dec=_f(df, "decoded_us"),
        _dra=_f(df, "drawable_us"), _upl=_f(df, "uploaded_us"), _lvl=_f(df, "tile_level"))
    key = ["resource", "wanted_us"]
    df["_key_fx"] = df["_fx"].fillna(np.inf)  # idxmin of a pair never drawn returns its first row
    win = df.loc[df.groupby(key, sort=False)["_key_fx"].idxmin()].set_index(key)
    started = df.groupby(key, sort=False)["_req"].min()
    out: pd.DataFrame = pd.DataFrame({
        "tile_level": win["_lvl"].astype(int), "started_us": started.reindex(win.index),
        "decoded_us": win["_dec"], "drawable_us": win["_dra"], "uploaded_us": win["_upl"],
        "first_exact_us": win["_fx"],
    }).reset_index()
    out["wait_s"] = (out["first_exact_us"] - _f(out, "wanted_us")) / 1e6
    return out


def download_delay_figure(lifecycle: pd.DataFrame) -> dict[str, object]:
    """The `download_delay` figure of the summary, from the lifecycle, by the rule of §3.7."""
    w = waits(lifecycle)
    d = w["wait_s"].dropna().to_numpy(np.float64)
    levels: dict[str, dict[str, float | int]] = {}
    for lvl, g in w.groupby("tile_level"):
        x = g["wait_s"].dropna().to_numpy(np.float64)
        levels[str(int(str(lvl)))] = {"p50_s": _pct(x, 50), "p95_s": _pct(x, 95), "count": int(x.size)}
    return {"p95_s": _pct(d, 95), "p50_s": _pct(d, 50), "max_s": float(d.max()) if d.size else 0.0,
            "never_drawn": int(w["wait_s"].isna().sum()), "per_level": levels}


def waterfall(by_version: Mapping[str, Sequence[pd.DataFrame]]) -> pd.DataFrame:
    """Per version, tile level and milestone: the median and the p95 of the time since `wanted_us` (s), over the waits
    that ended in an exact draw (one per `(resource, wanted_us)`), all valid runs pooled. A wait's `started` is the
    earliest request of the pair; the later milestones are those of the attempt that was drawn. Columns: `version`,
    `tile_level`, `milestone`, `median_s`, `p95_s`, `n`."""
    cols = {"wanted": "wanted_us", "started": "started_us", "loaded": "decoded_us", "drawable": "drawable_us",
            "uploaded": "uploaded_us", "first exact": "first_exact_us"}
    rows: list[dict[str, object]] = []
    for version, frames in by_version.items():
        w = pd.concat([waits(f) for f in frames], ignore_index=True)
        w = w[w["first_exact_us"].notna()]
        for level, g in w.groupby("tile_level"):
            t0 = _f(g, "wanted_us")
            for label, _ in MILESTONES:
                since = (_f(g, cols[label]) - t0) / 1e6
                since = since[~np.isnan(since)]
                rows.append({"version": version, "tile_level": int(str(level)), "milestone": label,
                             "median_s": float(np.median(since)), "p95_s": _pct(since, 95), "n": int(since.size)})
    out: pd.DataFrame = pd.DataFrame(rows)
    return out


def p95_total_by_run(by_version: Mapping[str, Sequence[pd.DataFrame]]) -> pd.DataFrame:
    """Per run, the p95 of the waits (s) at each tile level: the spread across repetitions. Columns: `version`,
    `repetition_index`, `tile_level`, `p95_s`."""
    rows: list[dict[str, object]] = []
    for version, frames in by_version.items():
        for i, df in enumerate(frames):
            w = waits(df)
            for level, g in w.groupby("tile_level"):
                rows.append({"version": version, "repetition_index": i, "tile_level": int(str(level)),
                             "p95_s": _pct(g["wait_s"].dropna().to_numpy(np.float64), 95)})
    out: pd.DataFrame = pd.DataFrame(rows)
    return out


# 2. The deficit along the flight --------------------------------------------------------------------------------

MOTIONS: tuple[str, ...] = ("hold", "path", "zoom out", "zoom in", "orbit")


def motion_class(kind: str, vertical_speed_mps: float) -> str:
    """The motion a frame is under, from its segment's kind: a zoom is out when the camera climbs, in when it falls."""
    if kind == "zoom":
        return "zoom out" if vertical_speed_mps >= 0 else "zoom in"
    return kind


def frame_table(anomalies: pd.DataFrame, flight: Flight) -> pd.DataFrame:
    """One row per drawn frame: `tape_s`, `frame_s`, `holes_fraction` (the `holes` row of `/anomalies`, a pixel
    counted once), `ground_speed_mps`, `agl_m`, `kind` (of the segment the frame falls in), `vertical_speed_mps` (the
    slope of `agl_m` along the tape) and `motion`. A frame that drew no tape instant is left out."""
    h = anomalies[(anomalies["detector"] == "holes") & anomalies["tape_s"].notna()].sort_values("frame")
    kinds = {s.index: s.kind for s in flight.segments}
    tape_s, agl = _f(h, "tape_s"), _f(h, "agl_m")
    kind = np.array([kinds.get(int(s), "unknown") for s in h["segment"]], dtype=object)
    vertical = np.gradient(agl, tape_s) if len(h) > 1 else np.zeros(len(h))
    out: pd.DataFrame = pd.DataFrame({
        "tape_s": tape_s, "frame_s": _f(h, "frame_s"), "holes_fraction": _f(h, "fraction"),
        "ground_speed_mps": _f(h, "ground_speed_mps"), "agl_m": agl, "kind": kind, "vertical_speed_mps": vertical,
        "motion": [motion_class(str(k), float(v)) for k, v in zip(kind, vertical)],
    })
    return out


def frame_tables(runs: Sequence[Run]) -> list[pd.DataFrame]:
    out = []
    for r in runs:
        session = r.session()
        out.append(frame_table(read_anomalies(session), read_flight(session)))
    return out


def aligned_band(reference_tape_s: F, tables: Sequence[pd.DataFrame], column: str) -> tuple[F, F, F]:
    """The median and the min-max of `column` over `tables` read at the frames nearest to each `reference_tape_s`
    (alignment by tape instant, §6). A table with no frame at an instant does not vote there; NaN where none does."""
    stack = np.vstack([take(t[column].to_numpy(np.float64),
                            align(reference_tape_s, t["tape_s"].to_numpy(np.float64), t["frame_s"].to_numpy(np.float64)))
                       for t in tables])
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", RuntimeWarning)  # an instant no run has a frame at is all-NaN, on purpose
        return np.nanmedian(stack, axis=0), np.nanmin(stack, axis=0), np.nanmax(stack, axis=0)


SPEED_EDGES_MPS: tuple[float, ...] = (0.0, 10.0, 30.0, 60.0, 100.0, 140.0, 220.0)
AGL_EDGES_M: tuple[float, ...] = (0.0, 100.0, 200.0, 400.0, 700.0, 1200.0)


def deficit_grid(tables: Sequence[pd.DataFrame], speed_edges: Sequence[float] = SPEED_EDGES_MPS,
                 agl_edges: Sequence[float] = AGL_EDGES_M) -> tuple[F, F]:
    """Where on the flight the screen is wrong, by motion. Returns (mean wrong share of the screen, seconds flown)
    per (height bin, speed bin), time-weighted by `frame_s` over the tables; the first is NaN in a bin never flown."""
    t = pd.concat(tables, ignore_index=True)
    w = _f(t, "frame_s")
    h = _f(t, "holes_fraction")
    bins = [list(agl_edges), list(speed_edges)]
    seconds, _, _ = np.histogram2d(_f(t, "agl_m"), _f(t, "ground_speed_mps"), bins=bins, weights=w)
    wrong, _, _ = np.histogram2d(_f(t, "agl_m"), _f(t, "ground_speed_mps"), bins=bins, weights=w * h)
    with np.errstate(all="ignore"):
        return np.where(seconds > 0, wrong / seconds, np.nan), seconds


def deficit_by_motion(tables: Sequence[pd.DataFrame]) -> pd.DataFrame:
    """The mean share of the screen wrong (time-weighted) and the seconds flown, per motion class of `MOTIONS`.
    Columns: `motion`, `share`, `seconds`; a class never flown has no row."""
    t = pd.concat(tables, ignore_index=True)
    rows = []
    for m in MOTIONS:
        g = t[t["motion"] == m]
        sec = float(g["frame_s"].sum())
        if sec > 0:
            rows.append({"motion": m, "share": float((g["holes_fraction"] * g["frame_s"]).sum()) / sec, "seconds": sec})
    out: pd.DataFrame = pd.DataFrame(rows)
    return out


# 3. The anatomy of swaps ----------------------------------------------------------------------------------------

SWAP_DETECTORS = ("texture_change", "vertex_change", "flicker")
Change = Literal["finer", "coarser", "same level"]
CHANGES: tuple[Change, ...] = ("coarser", "same level", "finer")


def change_class(level_from: int, level_to: int) -> Change:
    """What kind of change a swap was, from the two levels (§3.7): a finer level arrived, a coarser one came back, or
    another resource of the same level took the place. Whether it follows a cancel is `after_cancel`."""
    if level_to > level_from:
        return "finer"
    if level_to < level_from:
        return "coarser"
    return "same level"


def swaps(by_version: Mapping[str, Sequence[pd.DataFrame]]) -> pd.DataFrame:
    """The frames where a swap was seen, one row each: `version`, `repetition_index`, `detector`, `level_from`,
    `level_to`, `gap` (`level_to - level_from`), `change` (`change_class`), `role_to`, `after_cancel`, `magnitude`
    (code values for texture_change and flicker, screen pixels for vertex_change), `events`."""
    parts = []
    for version, frames in by_version.items():
        for i, an in enumerate(frames):
            s = an[an["detector"].isin(SWAP_DETECTORS) & (an["events"] > 0)]
            lf, lt = _f(s, "level_from"), _f(s, "level_to")
            parts.append(pd.DataFrame({
                "version": version, "repetition_index": i, "detector": s["detector"].to_numpy(),
                "level_from": lf.astype(int), "level_to": lt.astype(int), "gap": (lt - lf).astype(int),
                "change": [change_class(int(a), int(b)) for a, b in zip(lf, lt)],
                "role_to": s["role_to"].to_numpy(), "after_cancel": s["after_cancel"].astype(bool).to_numpy(),
                "magnitude": _f(s, "magnitude"), "events": _f(s, "events")}))
    out: pd.DataFrame = pd.concat(parts, ignore_index=True)
    return out


def swap_rates(by_version: Mapping[str, Sequence[pd.DataFrame]]) -> pd.DataFrame:
    """Events per minute of flight by version, detector, change class and `after_cancel`, averaged over the version's
    runs. Columns: `version`, `detector`, `change`, `after_cancel`, `per_minute`."""
    rows: list[dict[str, object]] = []
    for version, frames in by_version.items():
        total: dict[tuple[str, str, bool], float] = {}
        for an in frames:
            sw = swaps({version: [an]})
            minutes = float(an[an["detector"] == "hole_missing"]["frame_s"].sum()) / 60.0
            for (det, ch, ac), g in sw.groupby(["detector", "change", "after_cancel"]):
                k = (str(det), str(ch), bool(ac))
                total[k] = total.get(k, 0.0) + float(g["events"].sum()) / minutes
        rows += [{"version": version, "detector": d, "change": c, "after_cancel": a, "per_minute": v / len(frames)}
                 for (d, c, a), v in sorted(total.items())]
    out: pd.DataFrame = pd.DataFrame(rows)
    return out


def anomaly_tables(runs: Sequence[Run]) -> list[pd.DataFrame]:
    return [read_anomalies(r.session()) for r in runs]
