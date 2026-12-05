# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""`summary.json` (§3.7), the five figures in the owner's order, and `timeline.json`."""

from __future__ import annotations

import json
from dataclasses import dataclass

import numpy as np
import numpy.typing as npt

from .schema import FieldError, Obj, check_schema

FIGURES: tuple[str, ...] = ("holes", "download_delay", "flicker", "texture_change", "vertex_change")
"""The owner's order."""

FIGURE_UNITS: dict[str, str] = {
    "holes": "screen-seconds",
    "download_delay": "s (p95)",
    "flicker": "events/min",
    "texture_change": "changes/min",
    "vertex_change": "changes/min",
}


@dataclass(frozen=True)
class LevelDelay:
    p50_s: float
    p95_s: float
    count: int


@dataclass(frozen=True)
class Summary:
    run: str
    valid: bool
    holes: float
    holes_parts: dict[str, float]
    download_delay: float
    download_delay_parts: dict[str, float]
    download_delay_levels: dict[int, LevelDelay]
    flicker: float
    flicker_parts: dict[str, float]
    texture_change: float
    texture_change_parts: dict[str, float]
    vertex_change: float
    vertex_change_parts: dict[str, float]

    @property
    def figures(self) -> dict[str, float]:
        """Each figure's value, by name (`FIGURES`)."""
        return {name: float(getattr(self, name)) for name in FIGURES}


def _parts(o: Obj, names: tuple[str, ...]) -> dict[str, float]:
    return {n: o.number(n) for n in names}


def parse_summary(raw: object, where: str = "summary.json") -> Summary:
    o = check_schema(raw, where)
    h, d, f, t, v = (o.obj(n) for n in FIGURES)
    levels = {}
    for lvl, val in d.obj("per_tile_level").data.items():
        lo = Obj(val, f"{where}.download_delay.per_tile_level.{lvl}")
        try:
            key = int(lvl)
        except ValueError as e:
            raise FieldError(f"{where}: per_tile_level key {lvl!r} is not a level") from e
        levels[key] = LevelDelay(lo.number("p50_s"), lo.number("p95_s"), lo.integer("count"))
    return Summary(
        run=o.string("run"), valid=o.boolean("valid"),
        holes=h.number("screen_seconds"),
        holes_parts=_parts(h, ("missing", "coarse", "texture_late", "share")),
        download_delay=d.number("p95_s"),
        download_delay_parts={**_parts(d, ("p50_s", "max_s")), "never_drawn": float(d.integer("never_drawn"))},
        download_delay_levels=levels,
        flicker=f.number("per_minute"),
        flicker_parts={"id_events": float(f.integer("id_events")), "luma_events": float(f.integer("luma_events"))},
        texture_change=t.number("per_minute"), texture_change_parts=_parts(t, ("p95_delta_luma",)),
        vertex_change=v.number("per_minute"), vertex_change_parts=_parts(v, ("p95_px",)),
    )


def read_summary(data: bytes, where: str = "summary.json") -> Summary:
    return parse_summary(json.loads(data), where)


@dataclass(frozen=True)
class TimelineSegment:
    kind: str
    start_s: float
    end_s: float


@dataclass(frozen=True)
class Timeline:
    run: str
    valid: bool
    frames: int
    tape_s: npt.NDArray[np.float64]
    wall_s: npt.NDArray[np.float64]
    frame_s: npt.NDArray[np.float64]
    segments: tuple[TimelineSegment, ...]
    ground_speed_mps: npt.NDArray[np.float64]
    agl_m: npt.NDArray[np.float64]
    holes_fraction: npt.NDArray[np.float64]
    download_delay_s: npt.NDArray[np.float64]
    download_waiting: npt.NDArray[np.int64]


def parse_timeline(raw: object, where: str = "timeline.json") -> Timeline:
    o = check_schema(raw, where)
    n = o.integer("frames")

    def arr(name: str) -> npt.NDArray[np.float64]:
        v = o._typed(name, list, "an array")
        if len(v) != n:
            raise FieldError(f"{where}: field {name!r} has {len(v)} entries, expected frames = {n}")
        return np.asarray(v, dtype=np.float64)

    segments = tuple(TimelineSegment(g.string("kind"), g.number("start_s"), g.number("end_s"))
                     for g in o.objs("segments"))
    return Timeline(o.string("run"), o.boolean("valid"), n, arr("tape_s"), arr("wall_s"), arr("frame_s"), segments,
                    arr("ground_speed_mps"), arr("agl_m"), arr("holes_fraction"), arr("download_delay_s"), arr("download_waiting").astype(np.int64))


def read_timeline(data: bytes, where: str = "timeline.json") -> Timeline:
    return parse_timeline(json.loads(data), where)
