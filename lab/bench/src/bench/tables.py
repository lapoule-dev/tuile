# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""`lifecycle.parquet` (§3.6) and `anomalies.parquet` (§3.7), typed.

Each column is checked against the specification's type; a missing column, a column of another type, or a null in a
column that has none is a `ColumnError` naming the column. Nullable integers come back as pandas nullable integers
(`<NA>`), never as floats with a silent NaN.

The cause of a visible change is not a column: `level_from`, `level_to`, `role_to` and `after_cancel` are facts, and
`bench.analysis.change_class` derives the class from them."""

from __future__ import annotations

import io
from dataclasses import dataclass
from pathlib import Path

import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq

from .schema import ColumnError


@dataclass(frozen=True)
class Col:
    name: str
    type: pa.DataType
    nullable: bool = False


S, I64, U64, U32, U16, F64, F32, B = (pa.string(), pa.int64(), pa.uint64(), pa.uint32(), pa.uint16(),
                                      pa.float64(), pa.float32(), pa.bool_())

LIFECYCLE: tuple[Col, ...] = (
    Col("resource", S), Col("kind", S), Col("class", S), Col("tile", U64), Col("tile_level", U32),
    Col("layer", U16, True), Col("imagery_level", U32, True), Col("generation", U64, True),
    Col("urgency_first", S), Col("present_first", B), Col("wanted_us", I64),
    Col("requested_us", I64, True), Col("source", S, True),
    Col("first_byte_us", I64, True), Col("fetched_us", I64, True), Col("decoded_us", I64, True),
    Col("drawable_us", I64, True), Col("uploaded_us", I64, True),
    Col("first_drawn_us", I64, True), Col("first_drawn_frame", U64, True), Col("first_drawn_role", S, True),
    Col("first_exact_us", I64, True), Col("replaced_us", I64, True), Col("evicted_us", I64, True),
    Col("cancelled_us", I64, True), Col("cancel_reason", S, True),
    Col("bytes", U64), Col("bytes_landed", U64, True), Col("outcome", S),
)

DETECTORS = ("hole_missing", "hole_coarse", "hole_texture_late", "flicker", "texture_change", "vertex_change")

ANOMALIES: tuple[Col, ...] = (
    Col("frame", U64), Col("tape_s", F64), Col("wall_s", F64), Col("frame_s", F64), Col("detector", S),
    Col("pixels", U32), Col("fraction", F32), Col("magnitude", F32, True), Col("events", U32),
    Col("worst_resource", S, True),
    Col("segment", U16), Col("ground_speed_mps", F32), Col("agl_m", F32),
    Col("level_from", U32, True), Col("level_to", U32, True), Col("role_to", S, True),
    Col("after_cancel", B, True),
)

_INT_DTYPES: dict[pa.DataType, pd.api.extensions.ExtensionDtype] = {
    pa.int64(): pd.Int64Dtype(), pa.uint64(): pd.UInt64Dtype(), pa.uint32(): pd.UInt32Dtype(),
    pa.uint16(): pd.UInt16Dtype(),
}


def _same(found: pa.DataType, want: pa.DataType) -> bool:
    return bool(found == want or (want == pa.string() and found == pa.large_string()))


def _typed(table: pa.Table, columns: tuple[Col, ...], where: str) -> pd.DataFrame:
    names = set(table.column_names)
    for c in columns:
        if c.name not in names:
            raise ColumnError(f"{where}: column {c.name!r} is missing")
        found = table.schema.field(c.name).type
        if not _same(found, c.type):
            raise ColumnError(f"{where}: column {c.name!r} is {found}, expected {c.type}")
        if not c.nullable and table.column(c.name).null_count:
            raise ColumnError(f"{where}: column {c.name!r} has {table.column(c.name).null_count} null(s), expected none")
    table = table.select([c.name for c in columns])
    df: pd.DataFrame = table.to_pandas(types_mapper=_INT_DTYPES.get)
    return df


def _table(source: bytes | str | Path) -> pa.Table:
    return pq.read_table(io.BytesIO(source) if isinstance(source, bytes) else source)


def read_lifecycle(source: bytes | str | Path, where: str = "lifecycle.parquet") -> pd.DataFrame:
    """One row per (resource, generation). Times are µs on the run's wall clock (origin: first drawn frame)."""
    return _typed(_table(source), LIFECYCLE, where)


def read_anomalies(source: bytes | str | Path, where: str = "anomalies.parquet") -> pd.DataFrame:
    """One row per drawn frame per detector."""
    df = _typed(_table(source), ANOMALIES, where)
    unknown = sorted(set(df["detector"]) - set(DETECTORS))
    if unknown:
        raise ColumnError(f"{where}: column 'detector' holds unknown detector(s) {unknown}")
    return df


def table_from_frame(df: pd.DataFrame, columns: tuple[Col, ...]) -> pa.Table:
    """Write side, for the generator and the tests: a frame to a table of exactly the specification's types."""
    arrays = []
    for c in columns:
        s = df[c.name]
        if pa.types.is_integer(c.type):
            s = s.astype("Int64")
        arrays.append(pa.array(s.astype(object).where(s.notna(), None), type=c.type))
    return pa.table(arrays, schema=pa.schema([(c.name, c.type) for c in columns]))


FLIGHT: tuple[Col, ...] = (
    Col("tape_frame", U64), Col("tape_s", F64), Col("segment", U16), Col("segment_kind", S),
    Col("lon_deg", F64), Col("lat_deg", F64), Col("height_m", F64), Col("ground_m", F64), Col("agl_m", F64),
    Col("ground_speed_mps", F64), Col("vertical_speed_mps", F64), Col("heading_deg", F64), Col("pitch_deg", F64),
    Col("turn_rate_dps", F64),
)

SEGMENT_KINDS = ("path", "hold", "zoom", "orbit")


def read_flight(source: bytes | str | Path, where: str = "flight.parquet") -> pd.DataFrame:
    """`scenarios/<scenario>/<digest>/flight.parquet` (§3.8): the flight as composed, one row per tape frame."""
    df = _typed(_table(source), FLIGHT, where)
    unknown = sorted(set(df["segment_kind"]) - set(SEGMENT_KINDS))
    if unknown:
        raise ColumnError(f"{where}: column 'segment_kind' holds unknown kind(s) {unknown}")
    return df
