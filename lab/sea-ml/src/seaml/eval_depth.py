"""Depth on the held-out blocks against the hand rule it replaces, per band and per site.

The rule is `sea_depth_of_colour` (crates/tuile-sea/src/derive.wgsl): the green channel's byte to a depth on
a log ladder, 0.3 m on bright sand. It is applied to the same imagery the network reads, averaged to the
footprint grid. Only water texels with a depth label count.

    python -m seaml.eval_depth --data data/pilot --labels data/pilot-labels --net cache/pilot-depth/net.pt
"""

from __future__ import annotations

import argparse
import collections
import json
from pathlib import Path

import numpy as np
import torch

from .net import UNet
from .train_pilot import DEPTH, Windows, files_by_split

BANDS = (("0_10", 0.0, 10.0), ("10_20", 10.0, 20.0), ("20_30", 20.0, 30.0))


def green_rule(rgb: np.ndarray) -> np.ndarray:
    """`sea_depth_of_colour` of display bytes (..., 3)."""
    t = np.clip((rgb[..., 1] - 15.0) / 155.0, 0.0, 1.0)
    d = 150.0 * np.power(1.0 / 150.0, t)
    return np.where(rgb.min(-1) > 150.0, 0.3, d)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", type=Path, required=True)
    ap.add_argument("--labels", type=Path, required=True)
    ap.add_argument("--net", type=Path, required=True)
    ap.add_argument("--widths", default="16,32,48,64")
    ap.add_argument("--out", type=Path, default=None)
    ap.add_argument("--all", action="store_true", help="every window, not the held-out blocks: unseen sites")
    a = ap.parse_args()
    split = files_by_split(a.data)
    ds = Windows(sorted(split["train"] + split["val"]) if a.all else split["val"], a.labels)
    net = UNet(cin=3, widths=tuple(int(x) for x in a.widths.split(",")))
    net.load_state_dict(torch.load(a.net, map_location="cpu"))
    net.eval()
    total: dict[str, list[float]] = collections.defaultdict(lambda: [0.0, 0.0, 0.0])
    per: dict[str, dict[str, list[float]]] = collections.defaultdict(
        lambda: collections.defaultdict(lambda: [0.0, 0.0, 0.0])
    )
    with torch.no_grad():
        for i in range(len(ds)):
            img, water, _known, depth = ds[i]
            d = depth.numpy()
            m = np.isfinite(d) & (water.numpy() > 0.5)
            if not m.any():
                continue
            pred = torch.expm1(net(img[None])[0, DEPTH]).clamp(min=0).numpy()
            margin = (img.shape[-1] - 2 * d.shape[-1]) // 2
            rgb = (img.permute(1, 2, 0).numpy() * 255.0)[margin:-margin, margin:-margin]
            side = d.shape[-1]
            rule = green_rule(rgb.reshape(side, 2, side, 2, 3).mean((1, 3)))
            site = ds.files[i].parent.name
            for key, lo, hi in BANDS:
                mm = m & (d >= lo) & (d < hi)
                if mm.any():
                    for acc in (total[key], per[site][key]):
                        acc[0] += float(np.abs(pred - d)[mm].sum())
                        acc[1] += float(np.abs(rule - d)[mm].sum())
                        acc[2] += float(mm.sum())
    rec = {
        "bands": {
            k: {"net_mae": v[0] / v[2], "rule_mae": v[1] / v[2], "gain": 1 - v[0] / v[1], "texels": int(v[2])}
            for k, v in total.items()
        },
        "sites": {
            s: {
                k: {"net_mae": v[0] / v[2], "rule_mae": v[1] / v[2], "texels": int(v[2])}
                for k, v in b.items()
            }
            for s, b in sorted(per.items())
        },
    }
    text = json.dumps(rec, indent=2)
    print(text)
    if a.out:
        a.out.write_text(text + "\n")


if __name__ == "__main__":
    main()
