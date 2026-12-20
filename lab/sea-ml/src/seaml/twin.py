"""The differentiable twin of `sea_compose` (crates/tuile-sea/src/sea.wgsl).

The same function, term for term, in PyTorch: the sea's own hash and value
noise kept bit for bit (u32 arithmetic on int64 lanes), the body colour and
its hand-over to deep water, the light, the opacity and the foam. What the
learned fields will replace is gathered in `Look` (the deep colour, the
attenuation, the hand-over to deep water, the gain on the imagery's colour);
its defaults are the shader's constants, so with them the twin is the shader
and `oracle.py` proves it pixel for pixel.

Everything is broadcast over a leading batch shape: a `Surface`'s fields and
the other inputs are tensors of shape (...,) or (..., 3).
"""

from __future__ import annotations

from dataclasses import dataclass, field

import torch
from torch import Tensor

_M32 = 0xFFFFFFFF


def _mul32(a: Tensor, c: int) -> Tensor:
    """(a * c) mod 2^32 for a in [0, 2^32) on int64, without overflowing."""
    lo = a * (c & 0xFFFF)
    hi = ((a * (c >> 16)) & 0xFFFF) << 16
    return (lo + hi) & _M32


def hash21(ix: Tensor, iy: Tensor) -> Tensor:
    """`sea_hash21` of integer lattice points (int64 tensors), as f32 in [0, 1)."""
    h = (_mul32(ix & _M32, 0x9E3779B1) + _mul32(iy & _M32, 0x85EBCA77)) & _M32
    h = h ^ (h >> 15)
    h = _mul32(h, 0x2C1B3C6D)
    h = h ^ (h >> 12)
    h = _mul32(h, 0x297A2D39)
    h = h ^ (h >> 15)
    return h.to(torch.float32) * (1.0 / 4294967296.0)


def vnoise(px: Tensor, py: Tensor) -> Tensor:
    """`sea_vnoise`: the quintic value noise of the sea, at (px, py)."""
    ix, iy = torch.floor(px), torch.floor(py)
    fx, fy = px - ix, py - iy
    ux = fx * fx * fx * (fx * (fx * 6.0 - 15.0) + 10.0)
    uy = fy * fy * fy * (fy * (fy * 6.0 - 15.0) + 10.0)
    cx, cy = ix.to(torch.int64), iy.to(torch.int64)
    dt = px.dtype
    a = hash21(cx, cy).to(dt)
    b = hash21(cx + 1, cy).to(dt)
    d = hash21(cx, cy + 1).to(dt)
    e = hash21(cx + 1, cy + 1).to(dt)
    return mix(mix(a, b, ux), mix(d, e, ux), uy)


def mix(a, b, t):
    return a + (b - a) * t


def smoothstep(e0: float, e1: float, x: Tensor) -> Tensor:
    t = torch.clamp((x - e0) / (e1 - e0), 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


@dataclass
class Uniform:
    """What `sea_compose` reads of the sea's uniform."""

    time: float = 0.0  # params.x
    crest_norm: float = 1.0  # foam.w
    gusts: float = 0.7  # wind.x
    deep: tuple[float, float, float] = (0.010, 0.075, 0.160)  # look.xyz


@dataclass
class Surface:
    """`SeaSurface`: what the waves leave at a pixel."""

    normal: Tensor  # (..., 3), east-north-up
    crest: Tensor
    foam_age: Tensor
    aerated: Tensor
    state: Tensor
    gust: Tensor


@dataclass
class Look:
    """The hand-set constants the learned fields will take over.

    Each may be a float or a tensor broadcast against the batch: `deep` the
    deep water's colour (display-linear, (..., 3)), `k` the attenuation in
    m^-1, `deep_lo`/`deep_hi` the depths over which the body hands over to
    deep water, `local_gain` the gain on the imagery's own water colour. None
    for `deep` means the uniform's.
    """

    deep: Tensor | None = None
    k: Tensor | float = 0.45
    deep_lo: float = 25.0
    deep_hi: float = 110.0
    local_gain: Tensor | float = 1.1
    far_cap: float = 110.0
    extra: dict = field(default_factory=dict)


def _dot(a: Tensor, b: Tensor) -> Tensor:
    return (a * b).sum(-1)


# The value-noise fields `sea_compose` reads, in order: each a function of the
# position and the time only, never of what the learned fields set. Taken out
# so that the graph a device differentiates is elementwise arithmetic alone
# (the hash's integer work stays with the caller, who has the shader's).
NOISE = ("body", "foam_a", "foam_b", "lace", "run", "warp_x", "warp_y", "web_a", "web_b", "web_c")


def noise_fields(p: Tensor, t: float) -> Tensor:
    """The noise `compose` reads at `p` (..., 2) and time `t`: (..., len(NOISE))."""
    px, py = p[..., 0], p[..., 1]
    pwx = px + 1.6 * (vnoise(px * 0.31, py * 0.31) - 0.5)
    pwy = py + 1.6 * (vnoise(px * 0.31 + 17.0, py * 0.31 + 17.0) - 0.5)
    return torch.stack(
        [
            vnoise(px / 380.0 + t * 0.004, py / 380.0 + t * 0.004),
            vnoise(px * 1.3 + t * 0.15, py * 1.3 + t * 0.15),
            vnoise(px * 4.1 - t * 0.22, py * 4.1 - t * 0.22),
            vnoise(px / 9.0 + t * 0.10, py / 9.0 + t * 0.10),
            vnoise(px / 25.0, py / 25.0),
            pwx,
            pwy,
            vnoise(pwx * 0.55 + t * 0.03, pwy * 0.55 + t * 0.03),
            vnoise(pwx * 1.9 - t * 0.05, pwy * 1.9 - t * 0.05),
            vnoise(pwx * 6.1 + t * 0.07, pwy * 6.1 + t * 0.07),
        ],
        -1,
    )


def compose(
    p: Tensor | None,
    depth: Tensor,
    fp: Tensor,
    s: Surface,
    local: Tensor,
    has_local: Tensor,
    sun: Tensor,
    sun_col: Tensor,
    sky_r: Tensor,
    f: Tensor,
    r: Tensor,
    u: Uniform,
    look: Look | None = None,
    noise: Tensor | None = None,
) -> tuple[Tensor, Tensor]:
    """`sea_compose`: the sea's colour (..., 3) and opacity (...,), display-linear.

    `p` is (..., 2) metres east and north of the anchor; the rest as in the
    shader (`v` is not read by it and is not taken here). `noise`, when
    given, is `noise_fields(p, u.time)` computed elsewhere, and `p` is then
    not read.
    """
    look = look or Look()
    t = u.time
    dt = depth.dtype
    deep = look.deep if look.deep is not None else torch.tensor(u.deep, dtype=dt, device=depth.device)
    if noise is None:
        if p is None:
            raise ValueError("compose needs the position or its noise")
        noise = noise_fields(p, t)
    n = noise
    nz = {k: n[..., i] for i, k in enumerate(NOISE)}
    c = lambda x: x.unsqueeze(-1)

    far = smoothstep(2.0, 12.0, fp)
    d = mix(depth, torch.clamp(depth, min=look.far_cap), far)
    gain = look.local_gain
    if isinstance(gain, Tensor) and gain.dim() > 0:
        gain = c(gain)
    body = mix(mix(deep, local * gain, c(has_local)), deep, c(smoothstep(look.deep_lo, look.deep_hi, d)))
    body = body * c(0.90 + 0.22 * nz["body"])
    body = body * c(0.80 + 0.20 * s.state)
    body = body * c(mix(1.0, 1.10 - 0.32 * s.gust, u.gusts))
    lam = torch.clamp(_dot(s.normal, sun) / torch.clamp(sun[..., 2], min=0.15), 0.0, 2.0)
    body = body * c(mix(1.0, lam * lam, 0.85 - 0.45 * smoothstep(1.5, 10.0, fp)))
    body = body + torch.tensor([0.02, 0.10, 0.09], dtype=dt, device=depth.device) * 0.8 * c(
        smoothstep(0.15, 1.3, s.crest / u.crest_norm)
    )
    body = mix(
        body, torch.tensor([0.10, 0.36, 0.37], dtype=dt, device=depth.device), c(0.45 * s.aerated * s.aerated)
    )
    body = body * c(0.30 + 0.70 * smoothstep(0.0, 0.45, sun[..., 2]))

    rough = torch.clamp(smoothstep(0.2, 6.0, fp) + u.gusts * (s.gust - 0.5) * 0.9, 0.0, 1.0)
    rl = torch.clamp(_dot(r, sun), min=0.0)
    spec = torch.pow(rl, mix(110.0, 28.0, rough)) * 0.50 + torch.pow(rl, 9.0) * 0.07

    col = mix(body, sky_r, c(f)) + sun_col * c(spec)
    alpha = mix(1.0 - torch.exp(-d * look.k), 1.0, f)

    foam_n = 0.6 * nz["foam_a"] + 0.4 * nz["foam_b"]
    foam_n = mix(foam_n, 0.5, smoothstep(0.5, 3.0, fp))
    lace = (1.0 - smoothstep(0.0, 0.38, d)) * (0.45 + 0.75 * foam_n) * smoothstep(0.30, 0.70, nz["lace"])
    run = torch.sin(d * 2.2 + t * 0.9 + 5.0 * nz["run"])
    bands = smoothstep(0.80, 1.0, run) * (1.0 - smoothstep(0.25, 0.9, d)) * smoothstep(0.35, 0.65, foam_n)
    web = (
        0.55 * (1.0 - torch.abs(2.0 * nz["web_a"] - 1.0))
        + 0.30 * (1.0 - torch.abs(2.0 * nz["web_b"] - 1.0))
        + 0.15 * (1.0 - torch.abs(2.0 * nz["web_c"] - 1.0))
    )
    web = mix(web, 0.62, smoothstep(0.6, 3.0, fp))
    lip = smoothstep(0.0, 0.30, s.foam_age - (1.0 - web) * 0.95)
    foam = torch.clamp(lace + bands + lip, 0.0, 1.0)
    foam_col = (
        torch.tensor([0.80, 0.84, 0.86], dtype=dt, device=depth.device)
        * c(0.82 + 0.18 * web)
        * (
            sun_col * c(torch.clamp(sun[..., 2], min=0.0)) * 0.9
            + torch.tensor([0.30, 0.36, 0.44], dtype=dt, device=depth.device)
        )
    )
    col = mix(col, foam_col, c(foam))
    alpha = torch.maximum(alpha, foam * 0.92)
    return col, alpha
