"""The refinement a device runs: K gradient steps through the twin, as one graph.

tract only infers, so the steps are unrolled here, in PyTorch, and the whole
of them — the twin forward, its gradient, the update — is traced into a flat
graph of tensor operations (`make_fx`) and exported as ONNX: what tract loads
is the descent itself, with no autodiff of its own.

What is refined is a low-frequency correction, on a CONTROL x CONTROL grid of
control points, of the fields the network set (log depth, log attenuation, the
deep colour). A fixed matrix of tent weights (`tent`) takes the grid to the
texels; its weights sum to one at every texel, so two tiles that refine the
same overlap blend by partition of unity (spec: contiguous tiles). The loss is
the rendered sea against the imagery, plus a prior that keeps the correction
near zero, i.e. near the network's fields. The loss's exact terms are P3's to
settle; what this module proves is that the steps export and run alike.
"""

from __future__ import annotations

import math
from dataclasses import dataclass

import torch
from torch import Tensor
from torch.func import grad

from . import twin

CONTROL = 8
CHANNELS = ("log_depth", "log_k", "deep_r", "deep_g", "deep_b")

# Graph inputs, in order: name, shape given the texel count n.
INPUTS = (
    ("theta", lambda n: (len(CHANNELS), CONTROL, CONTROL)),
    ("log_depth", lambda n: (n,)),
    ("log_k", lambda n: (n,)),
    ("deep", lambda n: (n, 3)),
    ("local", lambda n: (n, 3)),
    ("has_local", lambda n: (n,)),
    ("fp", lambda n: (n,)),
    ("noise", lambda n: (n, len(twin.NOISE))),
    ("normal", lambda n: (n, 3)),
    ("crest", lambda n: (n,)),
    ("foam_age", lambda n: (n,)),
    ("aerated", lambda n: (n,)),
    ("state", lambda n: (n,)),
    ("gust", lambda n: (n,)),
    ("sun", lambda n: (n, 3)),
    ("sun_col", lambda n: (n, 3)),
    ("sky_r", lambda n: (n, 3)),
    ("f", lambda n: (n,)),
    ("r", lambda n: (n, 3)),
    ("under", lambda n: (n, 3)),
    ("target", lambda n: (n, 3)),
    ("time", lambda n: (1,)),
)


def tent(side: int, control: int = CONTROL, dtype=torch.float32) -> Tensor:
    """(side, control) linear-interpolation weights from control points to texel centres."""
    x = (torch.arange(side, dtype=torch.float64) + 0.5) / side * (control - 1)
    j = torch.arange(control, dtype=torch.float64)
    w = torch.clamp(1.0 - torch.abs(x[:, None] - j[None, :]), min=0.0)
    return (w / w.sum(1, keepdim=True)).to(dtype)


@dataclass(frozen=True)
class Config:
    side: int = 128  # texels a side of the refined window
    steps: int = 8  # K
    rate: tuple[float, ...] = (0.5, 0.5, 0.05, 0.05, 0.05)  # per channel
    prior: float = 0.05
    eps: float = 1e-3  # Charbonnier
    crest_norm: float = 1.0
    gusts: float = 0.7


def fields(theta: Tensor, wy: Tensor, wx: Tensor) -> Tensor:
    """The correction at the texels: (channels, side*side)."""
    c = torch.einsum("yi,cij,xj->cyx", wy, theta, wx)
    return c.reshape(c.shape[0], -1)


def _at_texels(theta: Tensor, wy: Tensor, wx: Tensor) -> tuple[Tensor, Tensor, Tensor]:
    """The three corrections at the texels, each taken from the grid first.

    Selecting a channel of the 8 x 8 grid rather than of the texels keeps
    the selection's backward on the grid: taken on the texels it became a
    scatter as large as the window, with an index tensor to match.
    """
    up = lambda g: torch.matmul(torch.matmul(wy, g), wx.T)
    n = wy.shape[0] * wx.shape[0]
    log_depth = up(theta[0]).reshape(n)
    log_k = up(theta[1]).reshape(n)
    deep = up(theta[2:5]).reshape(3, n).T
    return log_depth, log_k, deep


def render(theta: Tensor, x: dict, cfg: Config, wy: Tensor, wx: Tensor) -> Tensor:
    """The sea the corrected fields draw, over `under`: (n, 3), display-linear."""
    c_depth, c_k, c_deep = _at_texels(theta, wy, wx)
    depth = torch.exp(x["log_depth"] + c_depth)
    look = twin.Look(deep=x["deep"] + c_deep, k=torch.exp(x["log_k"] + c_k))
    s = twin.Surface(x["normal"], x["crest"], x["foam_age"], x["aerated"], x["state"], x["gust"])
    u = twin.Uniform(time=0.0, crest_norm=cfg.crest_norm, gusts=cfg.gusts)
    # The run of the bands is the only place the time enters outside the
    # noise: carried by the noise field instead, so the graph takes no
    # Python scalar (sin(d*2.2 + t*0.9 + 5 n) = sin(d*2.2 + 5 (n + 0.18 t))).
    shift = torch.zeros(len(twin.NOISE), dtype=x["noise"].dtype)
    shift[twin.NOISE.index("run")] = 0.18
    noise = x["noise"] + shift * x["time"]
    col, alpha = twin.compose(
        None,
        depth,
        x["fp"],
        s,
        x["local"],
        x["has_local"],
        x["sun"],
        x["sun_col"],
        x["sky_r"],
        x["f"],
        x["r"],
        u,
        look,
        noise=noise,
    )
    a = alpha.unsqueeze(-1)
    return col * a + x["under"] * (1.0 - a)


def loss(theta: Tensor, x: dict, cfg: Config, wy: Tensor, wx: Tensor) -> Tensor:
    e = render(theta, x, cfg, wy, wx) - x["target"]
    data = torch.sqrt(e * e + cfg.eps * cfg.eps).mean()
    return data + cfg.prior * (theta * theta).mean()


def descend(theta: Tensor, x: dict, cfg: Config, wy: Tensor, wx: Tensor) -> tuple[Tensor, Tensor]:
    """K steps from `theta`: the refined correction and the loss after each step (K + 1,)."""
    rate = torch.tensor(cfg.rate, dtype=theta.dtype).reshape(-1, 1, 1)
    g = grad(loss)
    trail = [loss(theta, x, cfg, wy, wx)]
    for _ in range(cfg.steps):
        theta = theta - rate * g(theta, x, cfg, wy, wx)
        trail.append(loss(theta, x, cfg, wy, wx))
    return theta, torch.stack(trail)


class Descent(torch.nn.Module):
    """`descend` with the inputs positional, for tracing and export."""

    def __init__(self, cfg: Config, dtype=torch.float32):
        super().__init__()
        self.cfg = cfg
        self.register_buffer("wy", tent(cfg.side, dtype=dtype))
        self.register_buffer("wx", tent(cfg.side, dtype=dtype))
        self.wy: Tensor
        self.wx: Tensor

    def forward(self, *args: Tensor) -> tuple[Tensor, Tensor]:
        x = {name: a for (name, _), a in zip(INPUTS, args)}
        return descend(x.pop("theta"), x, self.cfg, self.wy, self.wx)


def example(cfg: Config, seed: int = 0, dtype=torch.float32) -> tuple[Tensor, ...]:
    """Inputs a sea at rest gives: flat water, a lagoon to a deep channel, a day sky."""
    g = torch.Generator().manual_seed(seed)
    n = cfg.side * cfg.side
    yy, xx = torch.meshgrid(torch.linspace(0, 1, cfg.side), torch.linspace(0, 1, cfg.side), indexing="ij")
    depth = torch.exp(torch.log(torch.tensor(0.5)) + (xx * 5.0)).reshape(-1)  # 0.5 m to ~75 m
    sun = torch.nn.functional.normalize(torch.tensor([0.3, -0.4, 0.85]), dim=0).expand(n, 3)
    up = torch.tensor([0.0, 0.0, 1.0]).expand(n, 3)
    r = up
    p = torch.stack([xx.reshape(-1), yy.reshape(-1)], -1) * 2000.0
    rand = lambda *s: torch.rand(*s, generator=g)
    vals = {
        "theta": torch.zeros(len(CHANNELS), CONTROL, CONTROL),
        "log_depth": torch.log(depth),
        "log_k": torch.full((n,), math.log(0.45)),
        "deep": torch.tensor([0.010, 0.075, 0.160]).expand(n, 3).clone(),
        "local": 0.05 + 0.4 * rand(n, 3),
        "has_local": torch.ones(n),
        "fp": torch.full((n,), 1.0),
        "noise": twin.noise_fields(p, 0.0),
        "normal": up.clone(),
        "crest": torch.zeros(n),
        "foam_age": torch.zeros(n),
        "aerated": torch.zeros(n),
        "state": torch.ones(n),
        "gust": torch.full((n,), 0.5),
        "sun": sun.clone(),
        "sun_col": torch.tensor([1.0, 0.97, 0.9]).expand(n, 3).clone(),
        "sky_r": torch.tensor([0.35, 0.55, 0.8]).expand(n, 3).clone(),
        "f": torch.full((n,), 0.02),
        "r": r.clone(),
        "under": 0.2 + 0.5 * rand(n, 3),
        "target": 0.02 + 0.3 * rand(n, 3),
        "time": torch.zeros(1),
    }
    return tuple(vals[name].to(dtype).contiguous() for name, _ in INPUTS)


def trace(cfg: Config, args: tuple[Tensor, ...]) -> torch.fx.GraphModule:
    """The descent as a flat graph of aten operations, the gradient included."""
    from torch.fx.experimental.proxy_tensor import make_fx

    gm = make_fx(Descent(cfg, args[0].dtype))(*args)
    # Tracing leaves a copy on every constant it lifts: an identity here.
    for node in list(gm.graph.nodes):
        if node.op == "call_function" and node.target is torch.ops.aten.lift_fresh_copy.default:
            node.replace_all_uses_with(node.args[0])
            gm.graph.erase_node(node)
    gm.graph.lint()
    gm.recompile()
    return gm


class _Flat(torch.nn.Module):
    def __init__(self, gm: torch.fx.GraphModule):
        super().__init__()
        self.gm = gm

    def forward(self, *args):
        return tuple(self.gm(*args))


def export(cfg: Config, path: str, args: tuple[Tensor, ...]) -> None:
    """The traced descent as ONNX (the dynamo exporter: it decomposes the backward's operators)."""
    names = [name for name, _ in INPUTS]
    prog = torch.onnx.export(
        _Flat(trace(cfg, args)),
        args,
        input_names=names,
        output_names=["theta_out", "trail"],
        dynamo=True,
        optimize=False,
    )
    assert prog is not None
    prog.save(path)
    import onnx
    from onnx import helper

    m = onnx.load(path)
    # A ConstantOfShape with no value is a float32 zero by the standard;
    # tract 0.23.12 infers f64 for it and refuses the graph. Stated.
    for node in m.graph.node:
        if node.op_type == "ConstantOfShape" and not node.attribute:
            node.attribute.append(
                helper.make_attribute(
                    "value", helper.make_tensor("value", onnx.TensorProto.FLOAT, [1], [0.0])
                )
            )
        # The exporter keeps each operator's Python stack: most of the file,
        # and nothing a runtime reads.
        del node.metadata_props[:]
        node.doc_string = ""
    del m.graph.value_info[:]
    onnx.save(m, path)
