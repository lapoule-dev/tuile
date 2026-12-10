# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
# %% [markdown]
# # 03 — How big is a visible change, against the level gap and a cancel?
#
# **Question.** When the picture visibly changes — a drape whose luma jumps, a mesh whose vertices move, a pixel that
# goes A → B → A — how large is the change, and how does that follow from what the engine did: how many levels the
# drawn resource moved by (`level_to − level_from`: positive when a finer level arrived, negative when a coarser one
# came back, zero when another resource of the same level took the place), and whether the resource now drawn had an
# earlier generation cancelled (`after_cancel`)? Is a version worse because it changes more often, or because each
# change is bigger?
#
# Reads `/anomalies` of the valid runs' `session.mcap`: the rows of `flicker`, `texture_change` and `vertex_change` that have
# events carry `level_from`, `level_to`, `role_to` and `after_cancel` (§3.7). The class of a change is derived from them
# (`bench.analysis.change_class`), not stored. A row keeps the worst region of its frame: one point below is one
# frame's worst change.

# %%
import matplotlib.pyplot as plt
import numpy as np
from matplotlib.ticker import NullFormatter

from bench.analysis import CHANGES, anomaly_tables, swap_rates, swaps
from bench.repetitions import valid_runs
from bench.view import open_store, short, show, style

o = open_store()
by_version = {v: anomaly_tables(valid_runs(o.store, o.scenario, o.digest, v)) for v in o.versions}
sw = swaps(by_version)
rates = swap_rates(by_version)
print(o.scenario, o.digest, {short(v): len(t) for v, t in by_version.items()}, "valid runs; synthetic:", o.synthetic)
print(sw.groupby(["detector", "change", "after_cancel"]).size().to_string())

# %% [markdown]
# ## The size of a visible change against the level gap
#
# One column of panels per detector, one row per `after_cancel`. Each small marker is the worst change of one frame; the
# large marker with the dark outline is the median for that version at that gap. Versions sit side by side inside each
# gap, each with its own marker shape. The vertical axis is logarithmic; the dotted line is the checker's floor (two
# code values of luma; one aux pixel, four screen pixels, §5).

# %%
panels = [("texture_change", "change of the drape's luma (code values, 8-bit)", 2.0),
          ("vertex_change", "displacement of the vertices (screen pixels)", 4.0)]
rng = np.random.default_rng(0)  # jitter only
nv = len(o.versions)
fig, axes = plt.subplots(2, 2, figsize=(11.5, 8.2), sharey="col", layout="constrained")
for col, (det, label, floor) in enumerate(panels):
    s = sw[sw["detector"] == det]
    gaps = sorted(s["gap"].unique())
    for row, cancel in enumerate((False, True)):
        ax = axes[row, col]
        for i, v in enumerate(o.versions):
            st = style(i)
            for j, g in enumerate(gaps):
                m = s[(s["version"] == v) & (s["gap"] == g) & (s["after_cancel"] == cancel)]["magnitude"].to_numpy(np.float64)
                x = j + (i - (nv - 1) / 2) * 0.24
                ax.plot(x + rng.uniform(-0.07, 0.07, m.size), m, st["marker"], color=st["color"], alpha=0.3,
                        markersize=3.5, markeredgewidth=0)
                if m.size:
                    ax.plot([x], [np.median(m)], st["marker"], color=st["color"], markersize=10,
                            markeredgecolor="black", markeredgewidth=1.4, label=short(v) if j == 0 else None)
        ax.axhline(floor, color="black", linestyle=":", linewidth=1)
        ax.set_yscale("log")
        ax.set_yticks([2, 3, 5, 10, 20, 30, 50], ["2", "3", "5", "10", "20", "30", "50"])
        ax.yaxis.set_minor_formatter(NullFormatter())
        ax.set_xticks(range(len(gaps)), [f"{g:+d}" for g in gaps])
        ax.set_ylabel(label)
        ax.grid(axis="y", alpha=0.3, which="both")
        ax.set_title(f"{det.replace('_', ' ')}, {'after a cancel' if cancel else 'no cancel before'}", loc="left",
                     fontweight="bold")
axes[0, 0].legend(title="engine version (median)", frameon=False, loc="upper right")
fig.supxlabel("level gap, now minus before (negative: a coarser level came back; positive: a finer one arrived)")
show(fig, "03a_size_by_level_gap")

# %% [markdown]
# ## How often, by class of change and by cancel
#
# Events per minute of flight, averaged over each version's valid runs. A bar group is a class derived from the levels
# (coarser came back, same level, finer arrived), split by whether it follows a cancel (the second group of each pair). The
# hatch of a version stays the same in every panel.

# %%
fig, axes = plt.subplots(1, 3, figsize=(14, 4.6), layout="constrained")
cats = [(c, a) for c in CHANGES for a in (False, True)]
width = 0.8 / nv
for ax, det in zip(axes, ("flicker", "texture_change", "vertex_change")):
    r = rates[rates["detector"] == det]
    for i, v in enumerate(o.versions):
        st = style(i)
        y = [float(r[(r["version"] == v) & (r["change"] == c) & (r["after_cancel"] == a)]["per_minute"].sum())
             for c, a in cats]
        ax.bar(np.arange(len(cats)) + (i - (nv - 1) / 2) * width, y, width * 0.92, color=st["color"], hatch=st["hatch"],
               edgecolor="white", linewidth=0.5, label=short(v))
    ax.set_xticks(range(len(cats)), [f"{c}\n{'cancel' if a else 'no cancel'}" for c, a in cats], fontsize=8)
    ax.set_ylabel("events per minute of flight")
    ax.set_title(det.replace("_", " "), loc="left", fontweight="bold")
    ax.grid(axis="y", alpha=0.3)
axes[0].legend(title="engine version", frameon=False)
show(fig, "03b_rate_by_change")

# %% [markdown]
# ## How to read the pictures
#
# - **First figure.** A median that rises with |gap| says the size of a change is a matter of how many levels the
#   engine jumps; a median higher on the negative side than on the positive says coming back to a coarser level is
#   worse than arriving at a finer one, which is where to look for a fix. Compare the two rows: points higher in the
#   lower row are changes that follow a cancel. One version above the others at the same gap makes the change bigger.
# - **Second figure.** Rates, not sizes: a class can be harmless in size and still frequent. The `cancel` bars of
#   flicker are the cost of loads that are cancelled and restarted.
# - **Limits.** A row keeps the worst region of a frame, so a frame with several changes counts its largest size once
#   (the rate sums events, the size does not). Gaps seen only a few times have medians that are not worth reading.
