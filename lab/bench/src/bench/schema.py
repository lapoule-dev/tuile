# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""What a reader refuses: a schema it does not know, a field or a column that is missing or of the wrong type.

Every error names what is wrong, so a run written by a newer or a broken checker is never read as NaN."""

from __future__ import annotations

from typing import Any

KNOWN_SCHEMA = 1
"""The `schema` of manifest.json, summary.json and timeline.json this lab reads (§3.3)."""


class BenchError(ValueError):
    """Base of every refusal."""


class UnknownSchema(BenchError):
    def __init__(self, where: str, found: object) -> None:
        super().__init__(f"{where}: schema {found!r} is not known (this lab reads schema {KNOWN_SCHEMA})")


class FieldError(BenchError):
    """A JSON field that is missing or has the wrong type; the message carries its dotted path."""


class ColumnError(BenchError):
    """A Parquet column that is missing or has the wrong type, or a null in a column that has none."""


class Obj:
    """A JSON object read by dotted path: `o.string("engine.version")`. Anything off raises a `FieldError` naming the path."""

    def __init__(self, data: Any, where: str) -> None:
        self.data = data
        self.where = where

    def _at(self, path: str) -> Any:
        cur: Any = self.data
        for part in path.split("."):
            if not isinstance(cur, dict) or part not in cur:
                raise FieldError(f"{self.where}: field {path!r} is missing")
            cur = cur[part]
        return cur

    def _typed(self, path: str, kind: type | tuple[type, ...], name: str) -> Any:
        v = self._at(path)
        if isinstance(v, bool) and bool not in (kind if isinstance(kind, tuple) else (kind,)):
            raise FieldError(f"{self.where}: field {path!r} is a boolean, expected {name}")
        if not isinstance(v, kind):
            raise FieldError(f"{self.where}: field {path!r} is {type(v).__name__}, expected {name}")
        return v

    def string(self, path: str) -> str:
        return str(self._typed(path, str, "a string"))

    def integer(self, path: str) -> int:
        return int(self._typed(path, int, "an integer"))

    def number(self, path: str) -> float:
        return float(self._typed(path, (int, float), "a number"))

    def boolean(self, path: str) -> bool:
        return bool(self._typed(path, bool, "a boolean"))

    def strs(self, path: str) -> tuple[str, ...]:
        v = self._typed(path, list, "an array of strings")
        if not all(isinstance(s, str) for s in v):
            raise FieldError(f"{self.where}: field {path!r} holds a non-string")
        return tuple(v)

    def obj(self, path: str) -> Obj:
        self._typed(path, dict, "an object")
        return Obj(self._at(path), f"{self.where}.{path}")

    def objs(self, path: str) -> list[Obj]:
        v = self._typed(path, list, "an array of objects")
        return [Obj(x, f"{self.where}.{path}[{i}]") for i, x in enumerate(v)]


def check_schema(raw: object, where: str) -> Obj:
    """Wrap a parsed JSON document, refusing a `schema` other than the known one."""
    o = Obj(raw, where)
    found = o._at("schema")
    if isinstance(found, bool) or found != KNOWN_SCHEMA:
        raise UnknownSchema(where, found)
    return o
