# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
# %% [markdown]
# # 02 — Where on the flight is the screen wrong, and under which motion?
#
# **Question.** Along the scripted flight, at which tape instants does a share of the screen show no ground, ground
# that is too coarse, or imagery that is too late (the three hole detectors together), and what was the camera doing
# there: how fast over the ground, and how high above it? Is a version worse everywhere, or only in one kind of motion?
#
# Reads `timeline.json` (the per-frame share of the aux plane flagged by any hole detector, a pixel counted once) and
# `anomalies.parquet` of the valid runs. **Asked of the specification:** `anomalies.parquet` columns `ground_speed_mps`
# and `agl_m` (the camera's speed over the ground track, m/s, and its height above the terrain below it, m, on every
# row of the frame). Frames of different runs are matched by tape instant (§6), never by frame number.

# %%
import matplotlib.pyplot as plt
import numpy as np
from matplotlib.colors import PowerNorm

from bench.analysis import AGL_EDGES_M, SPEED_EDGES_MPS, aligned_band, deficit_grid, frame_tables
from bench.repetitions import valid_runs
from bench.view import open_store, short, show, style

o = open_store()
tables = {v: frame_tables(valid_runs(o.store, o.scenario, o.digest, v)) for v in o.versions}
ref = tables[o.versions[0]][0]  # the grid every other run is read on: the first run of the first version
ref_t = ref["tape_s"].to_numpy(np.float64)
print(o.scenario, o.digest, {short(v): len(t) for v, t in tables.items()}, "valid runs; synthetic:", o.synthetic)

# %% [markdown]
# ## The deficit along the tape, with the motion under it
#
# Top: the share of the screen wrong, median over a version's valid runs (band: min–max), smoothed over half a second
# of tape. The axis is linear below 0.5 % and logarithmic above, so that a small steady deficit and a large episode
# are both visible. Middle and bottom: what the camera was doing (the same for every version: it is the same tape).

# %%
def smooth(a: np.ndarray, n: int = 15) -> np.ndarray:
    k = np.ones(n) / n
    return np.convolve(np.pad(a, n // 2, mode="edge"), k, mode="valid")[: a.size]


fig, (top, mid, low) = plt.subplots(3, 1, figsize=(10, 7.6), sharex=True, height_ratios=[3, 1.2, 1.2],
                                    layout="constrained")
for i, v in enumerate(o.versions):
    s = style(i)
    med, lo, hi = aligned_band(ref_t, tables[v], "holes_fraction")
    top.fill_between(ref_t, smooth(lo) * 100, smooth(hi) * 100, color=s["color"], alpha=0.15, linewidth=0)
    top.plot(ref_t, smooth(med) * 100, color=s["color"], linestyle=s["linestyle"], linewidth=1.6, label=short(v),
             marker=s["marker"], markevery=120, markersize=6)
top.set_yscale("symlog", linthresh=0.5)
top.set_ylim(0, 40)
top.set_yticks([0, 0.25, 0.5, 1, 2, 5, 10, 20], ["0", "0.25", "0.5", "1", "2", "5", "10", "20"])
top.set_ylabel("share of the screen wrong (%)")
top.set_title("Holes along the flight", loc="left", fontweight="bold")
top.legend(title="engine version", frameon=False, ncol=3, loc="upper left")
top.grid(alpha=0.3)

mid.plot(ref_t, ref["ground_speed_mps"], color="black", linewidth=1.2)
mid.set_ylabel("ground speed\n(m/s)")
mid.grid(alpha=0.3)
low.plot(ref_t, ref["agl_m"], color="black", linewidth=1.2)
low.set_yscale("log")
low.set_ylabel("height above\nground (m)")
low.set_xlabel("tape instant (s)")
low.grid(alpha=0.3, which="both")
show(fig, "02a_deficit_along_tape")

# %% [markdown]
# ## The same frames, sorted by motion instead of by time
#
# Each cell is a pair (height above ground, ground speed); its number is the mean share of the screen wrong while the
# camera was in that pair, over a version's valid runs, weighted by frame duration. Grey cells were never flown.
# The colour scale is shared by the panels, so the cells compare across versions.

# %%
grids = {v: deficit_grid(tables[v]) for v in o.versions}
vmax = max(float(np.nanmax(g)) for g, _ in grids.values()) * 100
fig, axes = plt.subplots(1, len(o.versions), figsize=(4.7 * len(o.versions), 4.8), sharey=True, layout="constrained")
for ax, v in zip(np.atleast_1d(axes), o.versions):
    g, seconds = grids[v]
    ax.set_facecolor("#dddddd")
    im = ax.imshow(np.ma.masked_invalid(g * 100), origin="lower", aspect="auto", cmap="viridis_r",
                   norm=PowerNorm(0.5, vmin=0, vmax=vmax))
    for (r, c), val in np.ndenumerate(g):
        if not np.isnan(val):
            ax.text(c, r, f"{val * 100:.1f}", ha="center", va="center", fontsize=8,
                    color="white" if val * 100 > 0.45 * vmax else "black")
    ax.set_xticks(range(len(SPEED_EDGES_MPS) - 1),
                  [f"{a:.0f}–{b:.0f}" for a, b in zip(SPEED_EDGES_MPS[:-1], SPEED_EDGES_MPS[1:])], fontsize=8)
    ax.set_yticks(range(len(AGL_EDGES_M) - 1),
                  [f"{a:.0f}–{b:.0f}" for a, b in zip(AGL_EDGES_M[:-1], AGL_EDGES_M[1:])], fontsize=8)
    ax.set_xlabel("ground speed (m/s)")
    ax.set_title(short(v), loc="left", fontweight="bold")
np.atleast_1d(axes)[0].set_ylabel("height above ground (m)")
fig.colorbar(im, ax=list(np.atleast_1d(axes)), label="mean share of the screen wrong (%)", shrink=0.85)
fig.suptitle("Share of the screen wrong, by the camera's motion", x=0.01, ha="left", fontweight="bold")
show(fig, "02b_deficit_by_motion")

# %% [markdown]
# ## How to read the pictures
#
# - **First figure.** Look for a version whose line leaves the others while the speed panel peaks and the height panel
#   dips: that is a deficit that appears under fast, low flight. A version that is higher everywhere, in step with the
#   others, has a steady cost instead. Bands that overlap are noise.
# - **Second figure.** One bright cell in the corner of "fast" and "low" in one panel only is the same finding by
#   motion: it says which kind of flight to reproduce, not where on the tape. A whole row or column that is darker in
#   every panel is the flight itself being hard, not a version.
# - **Limits.** The sum of the three hole shares can count a pixel twice; the timeline's `holes_fraction` does not,
#   and is the one used here. Cells flown for a fraction of a second are noisy; the number of seconds per cell
#   (`deficit_grid` returns it) is not drawn.
