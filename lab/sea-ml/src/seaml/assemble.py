"""One training tree out of several harvests, as links: the judged windows out, whole sites held apart.

    python -m seaml.assemble --data data/pilot2 data/global --exclude data/review \
        --unseen new-caledonia-lagoon scotland-skye --out data/world --out-unseen data/unseen

A window's input reaches into its neighbours by the margin, so the neighbours of an excluded window go too.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path


def tile(p: Path) -> tuple[int, int, int]:
    z, x, y = map(int, p.stem.split("_"))
    return z, x, y


def ring(files: list[Path]) -> set[tuple[int, int, int]]:
    """The windows of `files` and their eight neighbours, whatever the site they were harvested under."""
    return {(z, x + dx, y + dy) for z, x, y in map(tile, files) for dx in (-1, 0, 1) for dy in (-1, 0, 1)}


def windows(root: Path) -> list[Path]:
    return sorted(f for f in root.glob("*/*.npz") if not f.name.endswith(".part.npz"))


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", type=Path, nargs="+", required=True)
    ap.add_argument("--exclude", type=Path, required=True)
    ap.add_argument("--unseen", nargs="*", default=[], help="sites kept whole for the evaluation")
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--out-unseen", type=Path, required=True)
    a = ap.parse_args()
    gone = ring(windows(a.exclude))
    count = {"train": 0, "unseen": 0, "excluded": 0}
    for f in (f for root in a.data for f in windows(root)):
        if tile(f) in gone:
            count["excluded"] += 1
            continue
        site = f.parent.name
        kind = "unseen" if site in a.unseen else "train"
        to = (a.out_unseen if kind == "unseen" else a.out) / site / f.name
        to.parent.mkdir(parents=True, exist_ok=True)
        if not to.is_symlink():
            to.symlink_to(f.resolve())
            count[kind] += 1
    print(json.dumps(count))


if __name__ == "__main__":
    main()
