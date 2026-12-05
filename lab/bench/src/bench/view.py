# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""What the notebooks share: opening a store, telling versions apart without colour alone, saving a figure.

Needs matplotlib (the `explore` extra)."""

from __future__ import annotations

import os
import tempfile
from dataclasses import dataclass
from pathlib import Path

import matplotlib

if os.environ.get("BENCH_FIGDIR"):
    matplotlib.use("Agg")  # a run that saves its figures needs no window
import matplotlib.pyplot as plt
from matplotlib.figure import Figure

from .store import Store
from .synth import DIGEST, SCENARIO, generate_store


@dataclass(frozen=True)
class Opened:
    store: Store
    scenario: str
    digest: str
    versions: list[str]
    synthetic: bool


def open_store() -> Opened:
    """`BENCH_STORE` (a directory, or an HTTP root) if set; otherwise a synthetic store written to a temporary
    directory. The scenario and digest come from `BENCH_SCENARIO` and `BENCH_DIGEST`, else the first listed."""
    where = os.environ.get("BENCH_STORE")
    synthetic = where is None
    if where is None:
        where = str(generate_store(Path(tempfile.mkdtemp(prefix="bench-")) / "store"))
    store = Store(where)  # for an access token: Store(url, headers={...}), supplied by the caller
    scenario = os.environ.get("BENCH_SCENARIO") or (SCENARIO if synthetic else store.scenarios()[0])
    digest = os.environ.get("BENCH_DIGEST") or (DIGEST if synthetic else store.digests(scenario)[0])
    return Opened(store, scenario, digest, store.versions(scenario, digest), synthetic)


# Okabe-Ito, which stays apart under the common colour-vision deficiencies; each version also has its own marker,
# line style and hatch, so a greyscale print still tells them apart.
STYLES: tuple[dict[str, str], ...] = (
    {"color": "#0072B2", "marker": "o", "linestyle": "-", "hatch": ""},
    {"color": "#D55E00", "marker": "s", "linestyle": "--", "hatch": "//"},
    {"color": "#009E73", "marker": "^", "linestyle": ":", "hatch": ".."},
    {"color": "#CC79A7", "marker": "D", "linestyle": "-.", "hatch": "xx"},
)


def style(i: int) -> dict[str, str]:
    return STYLES[i % len(STYLES)]


def short(version: str) -> str:
    """`v0.19.0-3615d44c0a1b` -> `v0.19.0` (the commit stays in the legend's title when needed)."""
    return version.split("-")[0]


def show(fig: Figure, name: str) -> None:
    """Show the figure; with `BENCH_FIGDIR` set, also save it there as `<name>.png`."""
    if fig.get_layout_engine() is None:
        fig.tight_layout()
    out = os.environ.get("BENCH_FIGDIR")
    if out:
        Path(out).mkdir(parents=True, exist_ok=True)
        fig.savefig(Path(out) / f"{name}.png", dpi=130)
        plt.close(fig)
    else:
        plt.show()
