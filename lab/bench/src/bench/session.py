# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""A run's one file, `session.mcap` (§3.4), read with the `mcap` package.

A run is this file and nothing else: its topics (JSON messages), and two metadata records, the manifest
(`tuile.bench.manifest`, §3.3) and the summary (`tuile.bench.summary`, §3.7), each a map of `schema` and `json`.

`finished_manifest` tells a finished run from an unfinished one by ranged reads, without the data section: the footer,
then the summary section, then the manifest record (§3.2)."""

from __future__ import annotations

import io
import json
import struct
from collections.abc import Callable, Iterable
from typing import Any

from mcap.data_stream import ReadDataStream
from mcap.reader import make_reader
from mcap.records import Metadata, MetadataIndex
from mcap.stream_reader import StreamReader

from .schema import BenchError, FieldError, UnknownSchema

MANIFEST_RECORD = "tuile.bench.manifest"
SUMMARY_RECORD = "tuile.bench.summary"
RECORD_SCHEMA = "1"
"""The `schema` key of both records this lab reads."""

MAGIC = b"\x89MCAP0\r\n"
FOOTER_LEN = 1 + 8 + 8 + 8 + 4
"""The footer record: opcode, length, `summary_start`, `summary_offset_start`, `summary_crc`."""
TAIL_LEN = FOOTER_LEN + len(MAGIC)

Json = dict[str, Any]


class SessionError(BenchError):
    """A file that is not a complete session, or a message that is not what its topic says."""


def record_json(record: Metadata, where: str) -> Any:
    """The JSON document a metadata record carries, refused when its `schema` key is not known."""
    found = record.metadata.get("schema")
    if found != RECORD_SCHEMA:
        raise UnknownSchema(f"{where}: record {record.name}", found)
    text = record.metadata.get("json")
    if text is None:
        raise FieldError(f"{where}: record {record.name} has no 'json' key")
    return json.loads(text)


class Session:
    """A whole `session.mcap` in memory: its topics' messages and its metadata records."""

    def __init__(self, data: bytes, where: str = "session.mcap") -> None:
        self.data = data
        self.where = where
        if len(data) < TAIL_LEN or data[-len(MAGIC):] != MAGIC:
            raise SessionError(f"{where}: not a complete MCAP file (no closing magic)")

    def _reader(self) -> Any:
        return make_reader(io.BytesIO(self.data))

    def metadata(self, name: str) -> Any | None:
        """The JSON of the metadata record `name`, or None when the file has none."""
        for record in self._reader().iter_metadata():
            if record.name == name:
                return record_json(record, self.where)
        return None

    def messages(self, topics: Iterable[str]) -> dict[str, list[Json]]:
        """Every JSON message of each topic, in the file's order (not re-sorted by log time)."""
        wanted = list(topics)
        out: dict[str, list[Json]] = {t: [] for t in wanted}
        for _, channel, message in self._reader().iter_messages(topics=wanted, log_time_order=False):
            if channel.message_encoding != "json":
                raise SessionError(f"{self.where}: {channel.topic} is {channel.message_encoding!r}, not json")
            doc = json.loads(message.data)
            if not isinstance(doc, dict):
                raise SessionError(f"{self.where}: a message of {channel.topic} is not a JSON object")
            out[channel.topic].append(doc)
        return out

    def topic(self, topic: str) -> list[Json]:
        return self.messages((topic,))[topic]


Ranged = Callable[[int, int], bytes]
"""`get(first, last)`: the bytes from `first` to `last`, both included, as an HTTP range answers them."""


def _records(data: bytes) -> list[Any]:
    """The records of the summary section through the footer (the reader checks the closing magic after it)."""
    return list(StreamReader(io.BytesIO(data), skip_magic=True).records)


def read_record(get: Ranged, size: int, name: str, where: str) -> Any | None:
    """The JSON of the metadata record `name` of the session of `size` bytes that `get` reads, by ranged reads only;
    None when the file is unfinished or has no such record (§3.2).

    Three reads: the footer and the closing magic; the summary section; the record. A file whose magic does not close
    it, or whose footer states no summary section, is unfinished."""
    if size < TAIL_LEN:
        return None
    tail = get(size - TAIL_LEN, size - 1)
    if len(tail) != TAIL_LEN or tail[-len(MAGIC):] != MAGIC or tail[0] != 0x02:
        return None
    (summary_start,) = struct.unpack_from("<Q", tail, 9)
    if summary_start == 0 or summary_start > size - TAIL_LEN:
        return None
    index = None
    for record in _records(get(summary_start, size - 1)):
        if isinstance(record, MetadataIndex) and record.name == name:
            index = record
    if index is None:
        return None
    raw = get(index.offset, index.offset + index.length - 1)
    # The record's own prefix (opcode and length), then its body.
    record = Metadata.read(ReadDataStream(io.BytesIO(raw[9:])))
    return record_json(record, where)


def finished_manifest(get: Ranged, size: int, where: str) -> Any | None:
    """The manifest of a finished run; None for an unfinished one (§3.2: finished = stored complete, with it)."""
    return read_record(get, size, MANIFEST_RECORD, where)
