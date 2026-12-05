# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The bench's store, read through the two requests of §3.2: `_list?prefix=` and an object GET.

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

from .manifest import Manifest, read_manifest
from .schema import BenchError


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

    @property
    def prefix(self) -> str:
        return f"runs/{self.scenario}/{self.digest}/{self.version}/{self.run_id}/"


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

    def run_refs(self, scenario: str, digest: str, version: str) -> list[RunRef]:
        """Finished runs only: a directory without `manifest.json` is unfinished and ignored (§3.2). Sorted by start."""
        listing = self.backend.list(f"runs/{scenario}/{digest}/{version}/")
        refs = []
        for run_id in _names(listing):
            ref = RunRef(scenario, digest, version, run_id)
            inside = self.backend.list(ref.prefix)
            if any(key == f"{ref.prefix}manifest.json" for key, _ in inside.objects):
                refs.append(ref)
        return sorted(refs, key=lambda r: r.run_id)

    def runs(self, scenario: str, digest: str, version: str) -> list[Run]:
        """Finished runs with their manifest read; a manifest of an unknown schema raises `UnknownSchema`."""
        return [self.run(ref) for ref in self.run_refs(scenario, digest, version)]

    def run(self, ref: RunRef) -> Run:
        key = f"{ref.prefix}manifest.json"
        return Run(self, ref, read_manifest(self.backend.get(key), key))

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

    def file(self, name: str) -> bytes:
        return self.store.get(f"{self.ref.prefix}{name}")
