# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The bench's store, read through the two requests of §3.2: `_list?prefix=` and an object GET (ranged or whole).

A run is one object, `session.mcap` (§3.2). It is finished when it is stored complete and carries the manifest record:
a lister tells so by ranged reads of its footer and summary section, without the data section.

Two backends answer them alike: a local directory (a copy of the bucket, or a synthetic store) and an HTTP root
(the worker in front of the bucket, or a development server). The caller supplies request headers, for an access
token; this module reads no environment and no file for them, and never prints them."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol
from urllib.parse import quote

import requests

from .manifest import Manifest, parse_manifest
from .schema import BenchError
from .session import MANIFEST_RECORD, SUMMARY_RECORD, Session, read_record
from .summary import Summary, parse_summary

SESSION = "session.mcap"


@dataclass(frozen=True)
class Listing:
    """One level under a prefix: `prefixes` end with `/`; `objects` are (key, size)."""

    prefix: str
    prefixes: tuple[str, ...]
    objects: tuple[tuple[str, int], ...]


class Backend(Protocol):
    def list(self, prefix: str) -> Listing: ...

    def get(self, key: str, byte_range: tuple[int, int] | None = None) -> bytes: ...


def _check_key(key: str) -> None:
    if key.startswith("/") or ".." in key.split("/"):
        raise BenchError(f"refused key {key!r}")


class LocalBackend:
    def __init__(self, root: str | Path) -> None:
        self.root = Path(root).resolve()

    def list(self, prefix: str) -> Listing:
        _check_key(prefix)
        head, _, stem = prefix.rpartition("/")
        directory = self.root / head if head else self.root
        prefixes: list[str] = []
        objects: list[tuple[str, int]] = []
        if directory.is_dir():
            base = f"{head}/" if head else ""
            for entry in sorted(directory.iterdir(), key=lambda p: p.name):
                if not entry.name.startswith(stem):
                    continue
                if entry.is_dir():
                    prefixes.append(f"{base}{entry.name}/")
                elif entry.is_file():
                    objects.append((f"{base}{entry.name}", entry.stat().st_size))
        return Listing(prefix, tuple(prefixes), tuple(objects))

    def get(self, key: str, byte_range: tuple[int, int] | None = None) -> bytes:
        _check_key(key)
        data = (self.root / key).read_bytes()
        return data if byte_range is None else data[byte_range[0] : byte_range[1] + 1]


class HttpBackend:
    def __init__(self, root: str, headers: Mapping[str, str] | None = None, timeout_s: float = 30.0) -> None:
        self.root = root.rstrip("/")
        self.headers = dict(headers or {})
        self.timeout_s = timeout_s

    def list(self, prefix: str) -> Listing:
        r = requests.get(f"{self.root}/_list", params={"prefix": prefix}, headers=self.headers,
                         timeout=self.timeout_s)
        r.raise_for_status()
        body = r.json()
        return Listing(
            str(body["prefix"]),
            tuple(str(p) for p in body["prefixes"]),
            tuple((str(o["key"]), int(o["size"])) for o in body["objects"]),
        )

    def get(self, key: str, byte_range: tuple[int, int] | None = None) -> bytes:
        headers = dict(self.headers)
        if byte_range is not None:
            headers["Range"] = f"bytes={byte_range[0]}-{byte_range[1]}"
        r = requests.get(f"{self.root}/{quote(key)}", headers=headers, timeout=self.timeout_s)
        r.raise_for_status()
        return r.content


def _names(listing: Listing) -> list[str]:
    return [p[len(listing.prefix) :].rstrip("/") for p in listing.prefixes]


@dataclass(frozen=True)
class RunRef:
    scenario: str
    digest: str
    version: str
    run_id: str
    size: int
    """The session object's size, from the listing."""

    @property
    def prefix(self) -> str:
        return f"runs/{self.scenario}/{self.digest}/{self.version}/{self.run_id}/"

    @property
    def key(self) -> str:
        return f"{self.prefix}{SESSION}"


class Store:
    """`Store("path/to/dir")` or `Store("https://host/root", headers={"Authorization": "..."})`."""

    def __init__(self, where: str | Path | Backend, headers: Mapping[str, str] | None = None) -> None:
        if isinstance(where, str) and where.startswith(("http://", "https://")):
            self.backend: Backend = HttpBackend(where, headers)
        elif isinstance(where, (str, Path)):
            self.backend = LocalBackend(where)
        else:
            self.backend = where

    def scenarios(self) -> list[str]:
        """Scenarios that have runs."""
        return _names(self.backend.list("runs/"))

    def digests(self, scenario: str) -> list[str]:
        return _names(self.backend.list(f"runs/{scenario}/"))

    def versions(self, scenario: str, digest: str) -> list[str]:
        return _names(self.backend.list(f"runs/{scenario}/{digest}/"))

    def _record(self, ref: RunRef, name: str) -> object | None:
        return read_record(lambda a, b: self.backend.get(ref.key, (a, b)), ref.size, name, ref.key)

    def run_refs(self, scenario: str, digest: str, version: str) -> list[RunRef]:
        """Finished runs only, sorted by start: a run whose `session.mcap` is missing, incomplete, or carries no
        manifest record is unfinished and ignored (§3.2). A manifest record of an unknown schema raises."""
        listing = self.backend.list(f"runs/{scenario}/{digest}/{version}/")
        refs = []
        for run_id in _names(listing):
            prefix = f"runs/{scenario}/{digest}/{version}/{run_id}/"
            sizes = dict(self.backend.list(prefix).objects)
            size = sizes.get(f"{prefix}{SESSION}")
            if size is None:
                continue
            ref = RunRef(scenario, digest, version, run_id, size)
            if self._record(ref, MANIFEST_RECORD) is not None:
                refs.append(ref)
        return sorted(refs, key=lambda r: r.run_id)

    def runs(self, scenario: str, digest: str, version: str) -> list[Run]:
        """Finished runs with their manifest read; a manifest of an unknown schema raises `UnknownSchema`."""
        return [self.run(ref) for ref in self.run_refs(scenario, digest, version)]

    def run(self, ref: RunRef) -> Run:
        raw = self._record(ref, MANIFEST_RECORD)
        if raw is None:
            raise BenchError(f"{ref.key}: not a finished run (no manifest record)")
        return Run(self, ref, parse_manifest(raw, f"{ref.key} {MANIFEST_RECORD}"))

    def summary(self, ref: RunRef) -> Summary | None:
        """The summary record, by ranged reads; None when the session has none."""
        raw = self._record(ref, SUMMARY_RECORD)
        return None if raw is None else parse_summary(raw, f"{ref.key} {SUMMARY_RECORD}")

    def get(self, key: str) -> bytes:
        return self.backend.get(key)


@dataclass(frozen=True)
class Run:
    store: Store
    ref: RunRef
    manifest: Manifest

    @property
    def valid(self) -> bool:
        return self.manifest.validity.valid

    def summary(self) -> Summary | None:
        return self.store.summary(self.ref)

    def session(self) -> Session:
        """The whole session, read once per call: keep it while it is used."""
        return Session(self.store.get(self.ref.key), self.ref.key)
