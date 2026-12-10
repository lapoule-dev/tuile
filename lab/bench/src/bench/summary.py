# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The summary (§3.7), typed: the JSON of the session's `tuile.bench.summary` metadata record, the five figures in
the owner's order and each detector's totals over `/anomalies`."""

from __future__ import annotations

from dataclasses import dataclass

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
class DetectorTotals:
    frames_flagged: int
    pixels: int
    events: int
    magnitude_max: float | None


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
    detector_order: tuple[str, ...]
    detectors: dict[str, DetectorTotals]

    @property
    def figures(self) -> dict[str, float]:
        """Each figure's value, by name (`FIGURES`)."""
        return {name: float(getattr(self, name)) for name in FIGURES}


def _parts(o: Obj, names: tuple[str, ...]) -> dict[str, float]:
    return {n: o.number(n) for n in names}


PER_LEVEL = "per_level"
"""The key of `download_delay`'s per tile level parts."""


def _totals(o: Obj) -> DetectorTotals:
    m = o.data.get("magnitude_max") if isinstance(o.data, dict) else None
    return DetectorTotals(o.integer("frames_flagged"), o.integer("pixels"), o.integer("events"),
                          None if m is None else o.number("magnitude_max"))


def parse_summary(raw: object, where: str = "tuile.bench.summary") -> Summary:
    o = check_schema(raw, where)
    h, d, f, t, v = (o.obj(n) for n in FIGURES)
    levels = {}
    for lvl, val in d.obj(PER_LEVEL).data.items():
        lo = Obj(val, f"{where}.download_delay.{PER_LEVEL}.{lvl}")
        try:
            key = int(lvl)
        except ValueError as e:
            raise FieldError(f"{where}: {PER_LEVEL} key {lvl!r} is not a level") from e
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
        detector_order=o.strs("detector_order"),
        detectors={name: _totals(Obj(val, f"{where}.detectors.{name}"))
                   for name, val in o.obj("detectors").data.items()},
    )
