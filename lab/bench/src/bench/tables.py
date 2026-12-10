# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The session's tables, typed: `/anomalies` (§3.7), the flight (`/flight/frame`, §3.4) and the lifecycle derived
from the raw topics (`bench.lifecycle`, §3.6).

Each field is checked against the specification's type; a missing field, a field of another type, or a null in a
field that has none is a `ColumnError` naming it. Integers come back as pandas nullable integers (`<NA>`), never as
floats with a silent NaN.

The cause of a visible change is not a field: `level_from`, `level_to`, `role_to` and `after_cancel` are facts, and
`bench.analysis.change_class` derives the class from them."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from typing import Any, Literal

import pandas as pd

from .schema import ColumnError
from .session import Session

Kind = Literal["str", "int", "uint64", "float", "bool"]


@dataclass(frozen=True)
class Col:
    name: str
    kind: Kind
    nullable: bool = False
    optional: bool = False
    """May be left out of a message (as `tape_s` of a frame that drew no tape instant); otherwise a field left out
    is an error even where null is allowed."""


S: Kind = "str"
I: Kind = "int"
U64: Kind = "uint64"
F: Kind = "float"
B: Kind = "bool"

LIFECYCLE: tuple[Col, ...] = (
    Col("resource", S), Col("kind", S), Col("class", S, True), Col("tile", U64), Col("tile_level", I),
    Col("layer", I, True), Col("imagery_level", I, True), Col("generation", I, True),
    Col("list_first", S, True), Col("present_first", B), Col("wanted_us", I),
    Col("requested_us", I, True), Col("source", S, True),
    Col("fetched_us", I, True), Col("decoded_us", I, True),
    Col("drawable_us", I, True), Col("uploaded_us", I, True),
    Col("first_drawn_us", I, True), Col("first_drawn_frame", I, True), Col("first_drawn_role", S, True),
    Col("first_exact_us", I, True), Col("replaced_us", I, True), Col("evicted_us", I, True),
    Col("cancelled_us", I, True), Col("cancel_reason", S, True),
    Col("bytes", I, True), Col("outcome", S),
)
"""One row per attempt, `(resource, generation)`. The former `first_byte_us` and `bytes_landed` have no source in the
session per attempt (§3.6) and are not here."""

PIXEL_DETECTORS = ("hole_missing", "hole_coarse", "hole_texture_late", "flicker", "texture_change", "vertex_change")
DETECTORS = ("hole_missing", "hole_coarse", "hole_texture_late", "holes", "flicker", "texture_change",
             "vertex_change", "download_delay")
"""`/anomalies`' detectors in their order (§3.7): the six pixel detectors, and the per-frame terms of the `holes` and
`download_delay` figures."""

ANOMALIES: tuple[Col, ...] = (
    Col("frame", I), Col("step", I), Col("tape_s", F, True, True), Col("wall_s", F), Col("frame_s", F), Col("detector", S),
    Col("pixels", I), Col("fraction", F), Col("magnitude", F, True), Col("events", I),
    Col("worst_resource", S, True),
    Col("segment", I), Col("ground_speed_mps", F), Col("agl_m", F),
    Col("level_from", I, True), Col("level_to", I, True), Col("role_to", S, True),
    Col("after_cancel", B, True),
)

FLIGHT: tuple[Col, ...] = (
    Col("tape_frame", I), Col("tape_s", F), Col("segment", I), Col("segment_kind", S),
    Col("lon_deg", F), Col("lat_deg", F), Col("height_m", F), Col("ground_m", F), Col("agl_m", F),
    Col("ground_speed_mps", F), Col("vertical_speed_mps", F), Col("heading_deg", F), Col("pitch_deg", F),
    Col("turn_rate_dps", F),
)

SEGMENT_KINDS = ("path", "hold", "zoom", "orbit")
"""The kinds the composer writes today; a reader shows another by its name and never refuses a run for it (§3.8)."""

_DTYPES: dict[Kind, str] = {"str": "object", "int": "Int64", "uint64": "UInt64", "float": "float64",
                            "bool": "boolean"}


def _fits(v: Any, kind: Kind) -> bool:
    if kind == "str":
        return isinstance(v, str)
    if kind == "bool":
        return isinstance(v, bool)
    if isinstance(v, bool):
        return False
    if kind in ("int", "uint64"):
        return isinstance(v, int) and (kind == "int" or v >= 0)
    return isinstance(v, (int, float))


def typed_frame(rows: Sequence[dict[str, Any]], columns: tuple[Col, ...], where: str) -> pd.DataFrame:
    """`rows` (JSON objects, or derived records) as a frame of exactly `columns`, each checked."""
    for i, row in enumerate(rows):
        for c in columns:
            if c.name not in row and not c.optional:
                raise ColumnError(f"{where}: field {c.name!r} is missing from row {i}")
            v = row.get(c.name)
            if v is None:
                if not c.nullable:
                    raise ColumnError(f"{where}: field {c.name!r} of row {i} is missing or null, expected a value")
                continue
            if not _fits(v, c.kind):
                raise ColumnError(f"{where}: field {c.name!r} of row {i} is {type(v).__name__} {v!r}, "
                                  f"expected {c.kind}")
    data = {c.name: pd.array([row.get(c.name) for row in rows], dtype=_DTYPES[c.kind])  # type: ignore[call-overload]
            for c in columns}
    out: pd.DataFrame = pd.DataFrame(data)
    plain_bools = [c.name for c in columns if c.kind == "bool" and not c.nullable]
    if plain_bools:
        out[plain_bools] = out[plain_bools].astype(bool)
    return out


ANOMALIES_TOPIC = "/anomalies"
FLIGHT_FRAME_TOPIC = "/flight/frame"
FLIGHT_SEGMENTS_TOPIC = "/flight/segments"


def read_anomalies(session: Session) -> pd.DataFrame:
    """`/anomalies`: one row per drawn frame per detector. Rows of a detector this lab does not know are left out,
    as the specification asks of a reader; a row of a version other than 1 is refused."""
    rows = session.topic(ANOMALIES_TOPIC)
    for i, r in enumerate(rows):
        if r.get("version") != 1:
            raise ColumnError(f"{session.where} {ANOMALIES_TOPIC}: row {i} is of version {r.get('version')!r}")
    known = [r for r in rows if r.get("detector") in DETECTORS]
    return typed_frame(known, ANOMALIES, f"{session.where} {ANOMALIES_TOPIC}")


@dataclass(frozen=True)
class FlightSegment:
    index: int
    kind: str
    first_frame: int
    frames: int
    start_s: float
    end_s: float


@dataclass(frozen=True)
class Flight:
    period: str
    frames: pd.DataFrame
    """One row per tape frame (`FLIGHT`)."""
    segments: tuple[FlightSegment, ...]


SEGMENT: tuple[Col, ...] = (Col("index", I), Col("kind", S), Col("first_frame", I), Col("frames", I),
                            Col("start_s", F), Col("end_s", F))


def read_flight(session: Session) -> Flight:
    """The flight as composed, carried from the tape into the session (§3.4): `/flight/segments` and
    `/flight/frame`. A segment kind this lab does not know is kept by its name."""
    got = session.messages((FLIGHT_SEGMENTS_TOPIC, FLIGHT_FRAME_TOPIC))
    where = f"{session.where} /flight"
    if len(got[FLIGHT_SEGMENTS_TOPIC]) != 1:
        raise ColumnError(f"{where}: {len(got[FLIGHT_SEGMENTS_TOPIC])} {FLIGHT_SEGMENTS_TOPIC} messages, expected 1")
    seg = got[FLIGHT_SEGMENTS_TOPIC][0]
    for r in [seg, *got[FLIGHT_FRAME_TOPIC]]:
        if r.get("version") != 1:
            raise ColumnError(f"{where}: a message of version {r.get('version')!r}")
    period = seg.get("period")
    if not isinstance(period, str):
        raise ColumnError(f"{where}/segments: field 'period' is not a string")
    listed = seg.get("segments")
    if not isinstance(listed, list):
        raise ColumnError(f"{where}/segments: field 'segments' is not an array")
    segments = typed_frame(listed, SEGMENT, f"{where}/segments")
    frames = typed_frame(got[FLIGHT_FRAME_TOPIC], FLIGHT, f"{where}/frame").sort_values("tape_frame")
    return Flight(period, frames.reset_index(drop=True), tuple(
        FlightSegment(int(s["index"]), str(s["kind"]), int(s["first_frame"]), int(s["frames"]), float(s["start_s"]),
                      float(s["end_s"])) for _, s in segments.iterrows()))
