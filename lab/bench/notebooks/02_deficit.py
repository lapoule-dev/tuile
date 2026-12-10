# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
# %% [markdown]
# # 02 — Where on the flight is the screen wrong, and under which motion?
#
# **Question.** Along the scripted flight, at which tape instants does a share of the screen show no ground, ground
# that is too coarse, or imagery that is too late (the three hole detectors together), and what was the camera doing
# there: how fast over the ground, and how high above it? Is a version worse everywhere, or only in one kind of motion?
#
# Reads each valid run's `session.mcap`: per frame, the `holes` row of `/anomalies` (the share of the aux plane flagged
# by any hole detector, a pixel counted once), with the camera's ground speed and height above the ground, and the
# flight's segments (`/flight/segments`, carried from the tape, §3.4). A zoom is "out" when the camera climbs and "in" when it falls. Frames of different runs are matched by tape
# instant (§6), never by frame number.

# %%
import matplotlib.pyplot as plt
import numpy as np
from matplotlib.colors import PowerNorm

from bench.analysis import (AGL_EDGES_M, MOTIONS, SPEED_EDGES_MPS, aligned_band, deficit_by_motion, deficit_grid,
                            frame_tables)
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
ref_segments = ref.assign(seg=(ref["motion"] != ref["motion"].shift()).cumsum()).groupby("seg")
for _, g in ref_segments:
    a, b = float(g["tape_s"].iloc[0]), float(g["tape_s"].iloc[-1])
    for ax in (top, mid, low):
        if g["motion"].iloc[0] in ("hold", "zoom in", "orbit"):
            ax.axvspan(a, b, color="#888888", alpha=0.10, linewidth=0)
    top.text((a + b) / 2, 31, str(g["motion"].iloc[0]), ha="center", va="top", fontsize=8.5, color="#333333")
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
# ## The same frames, by the motion the camera was under
#
# The share of the screen wrong, time-weighted, for each kind of motion of the scenario's segments: a hold, a path, a
# zoom out, a zoom in, an orbit (the turning). Bars of one version are side by side; the number under each motion is
# the seconds flown in it, per run.

# %%
by_motion = {v: deficit_by_motion(tables[v]) for v in o.versions}
fig, ax = plt.subplots(figsize=(9, 4.4), layout="constrained")
nv = len(o.versions)
width = 0.8 / nv
for i, v in enumerate(o.versions):
    st = style(i)
    d = by_motion[v].set_index("motion")
    y = [float(d["share"].get(m, np.nan)) * 100 for m in MOTIONS]
    ax.bar(np.arange(len(MOTIONS)) + (i - (nv - 1) / 2) * width, y, width * 0.92, color=st["color"], hatch=st["hatch"],
           edgecolor="white", linewidth=0.5, label=short(v))
secs = by_motion[o.versions[0]].set_index("motion")["seconds"] / len(tables[o.versions[0]])
ax.set_xticks(range(len(MOTIONS)), [f"{m}\n{float(secs.get(m, 0)):.0f} s" for m in MOTIONS])
ax.set_yscale("symlog", linthresh=0.5)
ax.set_yticks([0, 0.25, 0.5, 1, 2, 5, 10], ["0", "0.25", "0.5", "1", "2", "5", "10"])
ax.set_ylabel("mean share of the screen wrong (%)")
ax.set_xlabel("motion of the scenario segment (seconds flown per run)")
ax.set_title("Holes by motion", loc="left", fontweight="bold")
ax.legend(title="engine version", frameon=False, ncol=3, loc="upper left")
ax.grid(axis="y", alpha=0.3)
show(fig, "02c_deficit_by_segment")

# %% [markdown]
# ## How to read the pictures
#
# - **First figure.** Look for a version whose line leaves the others while the speed panel peaks and the height panel
#   dips: that is a deficit that appears under fast, low flight. A version that is higher everywhere, in step with the
#   others, has a steady cost instead. Bands that overlap are noise.
# - **Second figure.** One bright cell in the corner of "fast" and "low" in one panel only is the same finding by
#   motion: it says which kind of flight to reproduce, not where on the tape. A whole row or column that is darker in
#   every panel is the flight itself being hard, not a version.
# - **Third figure.** The same deficit by what the camera was doing, not by when. Bars of every version taller in one
#   motion (here a zoom in, and an orbit) say that motion is hard for the engine as a whole; one version's bar taller
#   in a path only is that version's own fast, low flight.
# - **Limits.** The sum of the three hole shares can count a pixel twice; the `holes` row does not,
#   and is the one used here. Cells flown for a fraction of a second are noisy; the number of seconds per cell
#   (`deficit_grid` returns it) is not drawn.
