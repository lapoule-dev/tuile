"""The parameter network: a small U-Net from the window's imagery (with margin) to the footprint's fields.

Plain operators only (conv, ReLU, average pool, nearest resize, concat), all of tract's well-trodden ones.
The input is the imagery at the reference level with its margin plus the terrain's water mask resampled to
it; the output is cropped to the footprint and taken to its grid (TILE a side). Channels of the output
follow the spec's contract (depth, P(optically deep), attenuation, deep colour, kind, ice, breaking,
P(water)); their heads and losses are P3's.
"""

from __future__ import annotations

import torch
from torch import nn

OUT = 1 + 1 + 1 + 3 + 6 + 1 + 1 + 1  # depth, deep, k, colour, kind (6), ice, breaking, water


def _block(i: int, o: int) -> nn.Sequential:
    return nn.Sequential(
        nn.Conv2d(i, o, 3, padding=1),
        nn.ReLU(inplace=True),
        nn.Conv2d(o, o, 3, padding=1),
        nn.ReLU(inplace=True),
    )


class UNet(nn.Module):
    def __init__(
        self,
        cin: int = 4,
        widths: tuple[int, ...] = (16, 32, 48, 64),
        out: int = OUT,
        margin: int = 64,
        scale: int = 2,
    ):
        super().__init__()
        self.margin, self.scale = margin, scale
        self.down = nn.ModuleList()
        c = cin
        for w in widths:
            self.down.append(_block(c, w))
            c = w
        self.up = nn.ModuleList()
        for w in reversed(widths[:-1]):
            self.up.append(_block(c + w, w))
            c = w
        self.head = nn.Conv2d(c, out, 1)
        self.pool = nn.AvgPool2d(2)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        skips = []
        for i, d in enumerate(self.down):
            x = d(x)
            if i < len(self.down) - 1:
                skips.append(x)
                x = self.pool(x)
        for u in self.up:
            x = nn.functional.interpolate(x, scale_factor=2, mode="nearest")
            x = u(torch.cat([x, skips.pop()], 1))
        m = self.margin
        x = x[..., m:-m, m:-m]
        return self.pool(self.head(x)) if self.scale == 2 else self.head(x)
