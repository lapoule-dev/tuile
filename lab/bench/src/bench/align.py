# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Alignment by tape instant, never by frame number (§6).

On the wall clock, frame n of one run and frame n of another show different poses. Each drawn frame records the
`tape_s` it drew; for each frame of the run *before*, the run *new* offers its frame of nearest `tape_s`. A gap larger
than half of the new run's frame duration at that point is `NO_FRAME`: no frame at this instant, which is information."""

from __future__ import annotations

import numpy as np
import numpy.typing as npt

NO_FRAME = -1


def align(before_tape_s: npt.ArrayLike, new_tape_s: npt.ArrayLike,
          new_frame_s: npt.ArrayLike) -> npt.NDArray[np.int64]:
    """For each frame of *before*, the index of the nearest frame of *new*, or `NO_FRAME`.

    `new_tape_s` must be sorted (a tape is played forward). The frame's duration is that of the chosen new frame."""
    t = np.asarray(before_tape_s, dtype=np.float64)
    n = np.asarray(new_tape_s, dtype=np.float64)
    d = np.asarray(new_frame_s, dtype=np.float64)
    if n.size == 0:
        return np.full(t.shape, NO_FRAME, dtype=np.int64)
    if np.any(np.diff(n) < 0):
        raise ValueError("new_tape_s must be sorted")
    right = np.clip(np.searchsorted(n, t), 0, n.size - 1)
    left = np.clip(right - 1, 0, n.size - 1)
    pick = np.where(np.abs(n[left] - t) <= np.abs(n[right] - t), left, right)
    gap = np.abs(n[pick] - t)
    return np.where(gap > d[pick] / 2, NO_FRAME, pick).astype(np.int64)


def take(values: npt.ArrayLike, index: npt.NDArray[np.int64]) -> npt.NDArray[np.float64]:
    """`values` of the new run read at `index`; NaN where there is no frame."""
    v = np.asarray(values, dtype=np.float64)
    return np.where(index == NO_FRAME, np.nan, v[np.where(index == NO_FRAME, 0, index)])
