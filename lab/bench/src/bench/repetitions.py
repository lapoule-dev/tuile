# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Repetitions and the rule of comparison (§6).

For one (scenario, digest, engine version): the valid runs, each of the five figures as its median and its spread
(min-max), and the invalid runs reported with their reasons, never dropped silently. Two versions differ on a figure
only when their ranges do not overlap; they are compared at all only on `REQUIRED_VALID` valid runs each and on one GPU
class."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from typing import Literal

import numpy as np

from .manifest import Manifest
from .store import Run, Store
from .summary import FIGURES, Summary, read_summary

REQUIRED_VALID = 3


@dataclass(frozen=True)
class Spread:
    median: float
    lo: float
    hi: float
    n: int


def spread(values: Sequence[float]) -> Spread:
    if not values:
        raise ValueError("a spread needs at least one value")
    a = np.asarray(values, dtype=np.float64)
    return Spread(float(np.median(a)), float(a.min()), float(a.max()), len(values))


def differs(a: Spread, b: Spread) -> bool:
    """True only when the two ranges do not overlap. Touching ranges overlap."""
    return a.hi < b.lo or b.hi < a.lo


@dataclass(frozen=True)
class InvalidRun:
    run_id: str
    repetition: int
    reasons: tuple[str, ...]


@dataclass(frozen=True)
class Repetitions:
    scenario: str
    digest: str
    version: str
    valid: tuple[tuple[Manifest, Summary], ...]
    invalid: tuple[InvalidRun, ...]
    figures: dict[str, Spread]
    """Empty when there is no valid run."""

    @property
    def gpu_class(self) -> tuple[str, str] | None:
        """The valid runs' GPU class, or None when there is none or they are mixed."""
        classes = {m.host.gpu_class for m, _ in self.valid}
        return next(iter(classes)) if len(classes) == 1 else None


def summarise(scenario: str, digest: str, version: str, runs: Sequence[tuple[Manifest, Summary | None]]) -> Repetitions:
    """Group runs already read. A valid run must come with its summary; an invalid one may come without."""
    valid: list[tuple[Manifest, Summary]] = []
    invalid: list[InvalidRun] = []
    for m, s in runs:
        if m.validity.valid:
            if s is None:
                raise ValueError(f"valid run {m.run_id} has no summary")
            valid.append((m, s))
        else:
            invalid.append(InvalidRun(m.run_id, m.repetition, m.validity.reasons))
    figures = {name: spread([s.figures[name] for _, s in valid]) for name in FIGURES} if valid else {}
    return Repetitions(scenario, digest, version, tuple(valid), tuple(invalid), figures)


def load_repetitions(store: Store, scenario: str, digest: str, version: str) -> Repetitions:
    runs: list[tuple[Manifest, Summary | None]] = []
    for run in store.runs(scenario, digest, version):
        runs.append((run.manifest, read_summary(run.file("summary.json")) if run.valid else None))
    return summarise(scenario, digest, version, runs)


def valid_runs(store: Store, scenario: str, digest: str, version: str) -> list[Run]:
    return [r for r in store.runs(scenario, digest, version) if r.valid]


Verdict = Literal["lower", "higher", "overlap"]


@dataclass(frozen=True)
class Comparison:
    """`after` against `before`. `verdicts` is empty, and `refused` says why, when the pair is not comparable."""

    before: str
    after: str
    verdicts: dict[str, Verdict]
    refused: str | None


def compare(before: Repetitions, after: Repetitions, required: int = REQUIRED_VALID) -> Comparison:
    ids = (before.version, after.version)
    for r in (before, after):
        if len(r.valid) < required:
            return Comparison(*ids, {}, f"{r.version} has {len(r.valid)} valid run(s), {required} are required")
    if before.digest != after.digest or before.scenario != after.scenario:
        return Comparison(*ids, {}, "the runs do not fly the same scenario digest")
    if before.gpu_class is None or before.gpu_class != after.gpu_class:
        return Comparison(*ids, {}, "the runs are not all on one GPU class")
    verdicts: dict[str, Verdict] = {}
    for name in FIGURES:
        a, b = before.figures[name], after.figures[name]
        verdicts[name] = "overlap" if not differs(a, b) else ("lower" if b.hi < a.lo else "higher")
    return Comparison(*ids, verdicts, None)
