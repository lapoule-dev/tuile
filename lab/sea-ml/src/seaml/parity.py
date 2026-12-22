"""P2 parity: the twin against the shader, on inputs drawn over the ranges a sea meets.

    python -m seaml.parity --crate ../../crates/tuile-sea --n 1000000

Criteria (plan, P2): |delta| <= 1/255 on 99.9 % of the pixels (every channel,
on display bytes), mean CIEDE2000 <= 0.5.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

import numpy as np
import torch

from . import oracle, twin


def draw(n: int, seed: int = 0) -> dict[str, np.ndarray]:
    g = np.random.default_rng(seed)
    unit = lambda v: v / np.linalg.norm(v, axis=1, keepdims=True)
    normal = unit(np.c_[g.normal(0, 0.25, (n, 2)), np.ones(n)])
    sun = unit(np.c_[g.normal(0, 1, (n, 2)), g.uniform(-0.1, 1.0, n)])
    w = np.clip((sun[:, 2] - 0.0) / 0.5, 0, 1)
    w = w * w * (3 - 2 * w)
    sun_col = np.c_[np.ones(n), 0.55 + 0.42 * w, 0.30 + 0.60 * w]
    r = unit(g.normal(0, 1, (n, 3)))
    r[:, 2] = np.abs(r[:, 2])
    has_local = g.choice([0.0, 1.0, 0.5], n, p=[0.3, 0.6, 0.1])
    foam_age = np.where(g.uniform(size=n) < 0.6, 0.0, g.uniform(0, 1, n))
    return {
        "p": g.uniform(-5000, 5000, (n, 2)),
        "depth": np.exp(g.uniform(np.log(0.02), np.log(400.0), n)),
        "fp": np.exp(g.uniform(np.log(0.03), np.log(60.0), n)),
        "normal": normal,
        "crest": g.uniform(-1.5, 1.5, n),
        "foam_age": foam_age,
        "aerated": g.uniform(0, 1, n) * (foam_age > 0),
        "state": g.uniform(0.4, 1.7, n),
        "gust": g.uniform(0, 1, n),
        "local": g.uniform(0, 1, (n, 3)) ** 2.2,
        "has_local": has_local,
        "v": unit(np.c_[g.normal(0, 1, (n, 2)), g.uniform(0.05, 1, n)]),
        "sun": sun,
        "sun_col": sun_col,
        "sky_r": g.uniform(0, 1, (n, 3)),
        "f": np.clip(0.02 + 0.98 * g.uniform(0, 1, n) ** 5, 0, 1),
        "r": r,
    }


def twin_of(rec: dict[str, np.ndarray], u: twin.Uniform, dtype=torch.float32, look=None):
    T = lambda k: torch.as_tensor(np.asarray(rec[k]), dtype=dtype)
    s = twin.Surface(T("normal"), T("crest"), T("foam_age"), T("aerated"), T("state"), T("gust"))
    col, alpha = twin.compose(
        T("p"),
        T("depth"),
        T("fp"),
        s,
        T("local"),
        T("has_local"),
        T("sun"),
        T("sun_col"),
        T("sky_r"),
        T("f"),
        T("r"),
        u,
        look,
    )
    return torch.cat([col, alpha.unsqueeze(-1)], -1)


def to_srgb(c: np.ndarray) -> np.ndarray:
    c = np.clip(c, 0, 1)
    return np.where(c <= 0.0031308, 12.92 * c, 1.055 * np.power(c, 1 / 2.4) - 0.055)


def lab(srgb: np.ndarray) -> np.ndarray:
    c = np.where(srgb <= 0.04045, srgb / 12.92, ((srgb + 0.055) / 1.055) ** 2.4)
    m = np.array(
        [
            [0.4124564, 0.3575761, 0.1804375],
            [0.2126729, 0.7151522, 0.0721750],
            [0.0193339, 0.1191920, 0.9503041],
        ]
    )
    xyz = c @ m.T / np.array([0.95047, 1.0, 1.08883])
    f = np.where(xyz > 216 / 24389, np.cbrt(xyz), (24389 / 27 * xyz + 16) / 116)
    return np.c_[116 * f[:, 1] - 16, 500 * (f[:, 0] - f[:, 1]), 200 * (f[:, 1] - f[:, 2])]


def ciede2000(l1: np.ndarray, l2: np.ndarray) -> np.ndarray:
    L1, a1, b1 = l1.T
    L2, a2, b2 = l2.T
    C1, C2 = np.hypot(a1, b1), np.hypot(a2, b2)
    Cm = (C1 + C2) / 2
    G = 0.5 * (1 - np.sqrt(Cm**7 / (Cm**7 + 25.0**7)))
    a1p, a2p = (1 + G) * a1, (1 + G) * a2
    C1p, C2p = np.hypot(a1p, b1), np.hypot(a2p, b2)
    h1p, h2p = np.degrees(np.arctan2(b1, a1p)) % 360, np.degrees(np.arctan2(b2, a2p)) % 360
    dLp, dCp = L2 - L1, C2p - C1p
    dh = h2p - h1p
    dh = np.where(C1p * C2p == 0, 0, np.where(dh > 180, dh - 360, np.where(dh < -180, dh + 360, dh)))
    dHp = 2 * np.sqrt(C1p * C2p) * np.sin(np.radians(dh / 2))
    Lpm, Cpm = (L1 + L2) / 2, (C1p + C2p) / 2
    hs = h1p + h2p
    hpm = np.where(
        C1p * C2p == 0,
        hs,
        np.where(np.abs(h1p - h2p) <= 180, hs / 2, np.where(hs < 360, (hs + 360) / 2, (hs - 360) / 2)),
    )
    T = (
        1
        - 0.17 * np.cos(np.radians(hpm - 30))
        + 0.24 * np.cos(np.radians(2 * hpm))
        + 0.32 * np.cos(np.radians(3 * hpm + 6))
        - 0.20 * np.cos(np.radians(4 * hpm - 63))
    )
    dth = 30 * np.exp(-(((hpm - 275) / 25) ** 2))
    Rc = 2 * np.sqrt(Cpm**7 / (Cpm**7 + 25.0**7))
    Sl = 1 + 0.015 * (Lpm - 50) ** 2 / np.sqrt(20 + (Lpm - 50) ** 2)
    Sc, Sh = 1 + 0.045 * Cpm, 1 + 0.015 * Cpm * T
    Rt = -np.sin(np.radians(2 * dth)) * Rc
    return np.sqrt((dLp / Sl) ** 2 + (dCp / Sc) ** 2 + (dHp / Sh) ** 2 + Rt * (dCp / Sc) * (dHp / Sh))


def measure(shader: np.ndarray, tw: np.ndarray) -> dict:
    sb = np.round(to_srgb(shader[:, :3]) * 255)
    tb = np.round(to_srgb(tw[:, :3]) * 255)
    ab, at = np.round(np.clip(shader[:, 3], 0, 1) * 255), np.round(np.clip(tw[:, 3], 0, 1) * 255)
    byte_delta = np.maximum(np.abs(sb - tb).max(1), np.abs(ab - at))
    de = ciede2000(lab(to_srgb(shader[:, :3])), lab(to_srgb(tw[:, :3])))
    return {
        "n": len(shader),
        "share_within_1_byte": float((byte_delta <= 1).mean()),
        "max_byte_delta": int(byte_delta.max()),
        "mean_ciede2000": float(de.mean()),
        "p999_ciede2000": float(np.quantile(de, 0.999)),
        "max_abs_linear": float(np.abs(shader - tw).max()),
    }


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--crate", type=Path, required=True)
    ap.add_argument("--n", type=int, default=1_000_000)
    ap.add_argument("--time", type=float, default=0.0)
    ap.add_argument("--seed", type=int, default=0)
    a = ap.parse_args()
    rec = draw(a.n, a.seed)
    u = twin.Uniform(time=a.time, crest_norm=0.8)
    shader = oracle.run(a.crate, rec, time=u.time, crest_norm=u.crest_norm, gusts=u.gusts, deep=u.deep)
    with torch.no_grad():
        tw = twin_of(rec, u).numpy()
    m = measure(shader, tw)
    m["accept"] = m["share_within_1_byte"] >= 0.999 and m["mean_ciede2000"] <= 0.5
    print(json.dumps(m, indent=2))


if __name__ == "__main__":
    main()
