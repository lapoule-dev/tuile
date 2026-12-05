# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""What the three notebooks compute, kept out of them so that it is typed and tested.

Everything takes the tables of VALID runs, grouped by engine version; an invalid run never reaches here (§6)."""

from __future__ import annotations

import warnings
from collections.abc import Mapping, Sequence

import numpy as np
import numpy.typing as npt
import pandas as pd

from .align import align, take
from .store import Run
from .summary import Timeline, read_timeline
from .tables import read_anomalies, read_lifecycle

F = npt.NDArray[np.float64]

MILESTONES: tuple[tuple[str, str], ...] = (
    ("wanted", "wanted_us"), ("started", "requested_us"), ("loaded", "decoded_us"),
    ("drawable", "drawable_us"), ("uploaded", "uploaded_us"), ("first exact", "first_exact_us"),
)
"""The lifecycle waterfall: label and the `lifecycle.parquet` column that stamps it."""


def lifecycles(runs: Sequence[Run]) -> list[pd.DataFrame]:
    return [read_lifecycle(r.file("lifecycle.parquet")) for r in runs]


# 1. The waterfall -----------------------------------------------------------------------------------------------

def waterfall(by_version: Mapping[str, Sequence[pd.DataFrame]]) -> pd.DataFrame:
    """Per version, tile level and milestone: the median and the p95 of the time since `wanted_us` (s), over the
    attempts that were drawn exact (`first_exact_us` set), all valid runs pooled. Columns: `version`, `tile_level`,
    `milestone`, `median_s`, `p95_s`, `n`."""
    rows: list[dict[str, object]] = []
    for version, frames in by_version.items():
        df = pd.concat(frames, ignore_index=True)
        df = df[df["first_exact_us"].notna()]
        for level, g in df.groupby("tile_level"):
            t0 = g["wanted_us"].to_numpy(np.float64)
            for label, col in MILESTONES:
                since = (g[col].astype("float64").to_numpy(np.float64) - t0) / 1e6
                since = since[~np.isnan(since)]
                rows.append({"version": version, "tile_level": int(level), "milestone": label,
                             "median_s": float(np.median(since)), "p95_s": float(np.percentile(since, 95)),
                             "n": int(since.size)})
    out: pd.DataFrame = pd.DataFrame(rows)
    return out


def p95_total_by_run(by_version: Mapping[str, Sequence[pd.DataFrame]]) -> pd.DataFrame:
    """Per run, the p95 of `first_exact_us - wanted_us` (s) at each tile level: the spread across repetitions.
    Columns: `version`, `repetition_index`, `tile_level`, `p95_s`."""
    rows: list[dict[str, object]] = []
    for version, frames in by_version.items():
        for i, df in enumerate(frames):
            df = df[df["first_exact_us"].notna()]
            for level, g in df.groupby("tile_level"):
                d = (g["first_exact_us"].astype("float64") - g["wanted_us"].astype("float64")).to_numpy(np.float64) / 1e6
                rows.append({"version": version, "repetition_index": i, "tile_level": int(level),
                             "p95_s": float(np.percentile(d, 95))})
    out: pd.DataFrame = pd.DataFrame(rows)
    return out


# 2. The deficit along the flight --------------------------------------------------------------------------------

def frame_table(timeline: Timeline, anomalies: pd.DataFrame) -> pd.DataFrame:
    """One row per drawn frame: `tape_s`, `frame_s`, `holes_fraction` (timeline), and the asked `ground_speed_mps`
    and `agl_m` (anomalies, read with `asked=True`)."""
    a = anomalies[anomalies["detector"] == "hole_missing"].sort_values("frame")
    if len(a) != timeline.frames:
        raise ValueError(f"timeline has {timeline.frames} frames, anomalies {len(a)}")
    out: pd.DataFrame = pd.DataFrame({
        "tape_s": timeline.tape_s, "frame_s": timeline.frame_s, "holes_fraction": timeline.holes_fraction,
        "ground_speed_mps": a["ground_speed_mps"].to_numpy(np.float64), "agl_m": a["agl_m"].to_numpy(np.float64),
    })
    return out


def frame_tables(runs: Sequence[Run]) -> list[pd.DataFrame]:
    return [frame_table(read_timeline(r.file("timeline.json")), read_anomalies(r.file("anomalies.parquet"), asked=True))
            for r in runs]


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
    w = t["frame_s"].to_numpy(np.float64)
    h = t["holes_fraction"].to_numpy(np.float64)
    seconds, _, _ = np.histogram2d(t["agl_m"].to_numpy(np.float64), t["ground_speed_mps"].to_numpy(np.float64),
                                   bins=[list(agl_edges), list(speed_edges)], weights=w)
    wrong, _, _ = np.histogram2d(t["agl_m"].to_numpy(np.float64), t["ground_speed_mps"].to_numpy(np.float64),
                                 bins=[list(agl_edges), list(speed_edges)], weights=w * h)
    with np.errstate(all="ignore"):
        return np.where(seconds > 0, wrong / seconds, np.nan), seconds


# 3. The anatomy of swaps ----------------------------------------------------------------------------------------

SWAP_DETECTORS = ("texture_change", "vertex_change", "flicker")


def swaps(by_version: Mapping[str, Sequence[pd.DataFrame]]) -> pd.DataFrame:
    """The frames where a swap was seen, one row each: `version`, `repetition_index`, `detector`, `cause`,
    `magnitude` (code values for texture_change and flicker, screen pixels for vertex_change), `events`.
    Anomaly tables read with `asked=True`."""
    parts = []
    for version, frames in by_version.items():
        for i, an in enumerate(frames):
            s = an[an["detector"].isin(SWAP_DETECTORS) & (an["events"] > 0)]
            parts.append(pd.DataFrame({
                "version": version, "repetition_index": i, "detector": s["detector"].to_numpy(),
                "cause": s["cause"].to_numpy(), "magnitude": s["magnitude"].to_numpy(np.float64),
                "events": s["events"].to_numpy(np.float64)}))
    out: pd.DataFrame = pd.concat(parts, ignore_index=True)
    return out


def swap_rates(by_version: Mapping[str, Sequence[pd.DataFrame]]) -> pd.DataFrame:
    """Events per minute of flight by version, detector and cause, averaged over the version's runs. Columns:
    `version`, `detector`, `cause`, `per_minute`."""
    rows: list[dict[str, object]] = []
    for version, frames in by_version.items():
        total: dict[tuple[str, str], float] = {}
        for an in frames:
            minutes = float(an[an["detector"] == "hole_missing"]["frame_s"].sum()) / 60.0
            s = an[an["detector"].isin(SWAP_DETECTORS) & (an["events"] > 0)]
            for (det, cause), g in s.groupby(["detector", "cause"]):
                total[(str(det), str(cause))] = total.get((str(det), str(cause)), 0.0) + float(g["events"].sum()) / minutes
        rows += [{"version": version, "detector": d, "cause": c, "per_minute": v / len(frames)}
                 for (d, c), v in sorted(total.items())]
    out: pd.DataFrame = pd.DataFrame(rows)
    return out


def anomaly_tables(runs: Sequence[Run]) -> list[pd.DataFrame]:
    return [read_anomalies(r.file("anomalies.parquet"), asked=True) for r in runs]
