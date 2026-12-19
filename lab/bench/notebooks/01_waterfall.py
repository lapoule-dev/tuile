# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
# %% [markdown]
# # 01 — Where does the time go between "wanted" and "drawn exact"?
#
# **Question.** For each tile level, and for each engine version: how long does a tile take from the first step that
# wants it to the first frame that draws it exact, and which stage of its life takes that time — the budget's queue
# (wanted → started), the transfer and decode (started → loaded), the wait for a draw slot (loaded → drawable), the
# upload (drawable → uploaded), or the last wait for an exact draw (uploaded → first exact)?
#
# Reads the lifecycle of the valid runs of one scenario digest, derived from the raw topics of each run's `session.mcap`
# (§3.6), one wait per `(resource, wanted_us)`. Without `BENCH_STORE` it runs on a synthetic store (`bench.synth`): invented numbers, with planted effects, that say nothing about the engine.

# %%
from pathlib import Path

import matplotlib.pyplot as plt
import numpy as np

from bench.analysis import lifecycles, p95_total_by_run, waterfall
from bench.repetitions import valid_runs
from bench.view import open_store, short, show, style

o = open_store()
by_version = {v: lifecycles(valid_runs(o.store, o.scenario, o.digest, v)) for v in o.versions}
print(o.scenario, o.digest, {short(v): len(f) for v, f in by_version.items()}, "valid runs; synthetic:", o.synthetic)

# %% [markdown]
# ## The waterfall: median time since "wanted", stage by stage, one panel per version
#
# Bar segments are the differences between the medians of successive milestones, one wait per resource and wanted
# instant (a cancelled attempt followed by another is one wait, §3.7); each stage has its own colour and its own hatch. The diamond is the p95 of the whole
# trip (wanted → first exact): the tail is what a viewer waits for.

# %%
w = waterfall(by_version)
stages = ["wanted", "started", "loaded", "drawable", "uploaded", "first exact"]
stage_style = [("#E69F00", ""), ("#56B4E9", "///"), ("#F0E442", "xxx"), ("#009E73", "ooo"), ("#CC79A7", "\\\\\\")]
levels = sorted(w["tile_level"].unique())
xmax = float(w[w["milestone"] == "first exact"]["p95_s"].max()) * 1.08

fig, axes = plt.subplots(1, len(o.versions), figsize=(4.6 * len(o.versions), 5.0), sharex=True, sharey=True,
                         layout="constrained")
for ax, v in zip(np.atleast_1d(axes), o.versions):
    wv = w[w["version"] == v]
    left = np.zeros(len(levels))
    med = {m: np.array([wv[(wv["tile_level"] == lv) & (wv["milestone"] == m)]["median_s"].iloc[0] for lv in levels])
           for m in stages}
    for i in range(1, len(stages)):
        width = med[stages[i]] - med[stages[i - 1]]
        colour, hatch = stage_style[i - 1]
        ax.barh(range(len(levels)), width, left=med[stages[i - 1]], height=0.62, color=colour, hatch=hatch,
                edgecolor="black", linewidth=0.5, label=f"{stages[i - 1]} → {stages[i]}")
    p95 = np.array([wv[(wv["tile_level"] == lv) & (wv["milestone"] == "first exact")]["p95_s"].iloc[0] for lv in levels])
    ax.plot(p95, range(len(levels)), "D", color="black", markersize=5, label="p95 of the whole trip")
    ax.set_yticks(range(len(levels)), [str(lv) for lv in levels])
    ax.set_title(short(v), loc="left", fontweight="bold")
    ax.set_xlim(0, xmax)
    ax.set_xlabel("time since first wanted (s)")
    ax.grid(axis="x", alpha=0.3)
np.atleast_1d(axes)[0].set_ylabel("tile level (finer →)")
handles, labels = np.atleast_1d(axes)[-1].get_legend_handles_labels()
fig.legend(handles, labels, loc="outside lower center", ncol=3, frameon=False)
fig.suptitle("Median time at each stage of a tile's life, by version", x=0.01, ha="left", fontweight="bold")
show(fig, "01a_waterfall")

# %% [markdown]
# ## The tail by level: p95 of the whole trip, with the spread over repetitions
#
# One line per version, one marker per level; the band is the min–max over the version's valid runs. Two versions
# differ at a level only where their bands do not overlap (§6).

# %%
runs = p95_total_by_run(by_version)
fig, ax = plt.subplots(figsize=(7.2, 4.4))
for i, v in enumerate(o.versions):
    s = style(i)
    rv = runs[runs["version"] == v]
    g = rv.groupby("tile_level")["p95_s"]
    lv = np.array(sorted(rv["tile_level"].unique()))
    lo, hi, med = (np.array([g.get_group(x).agg(f) for x in lv]) for f in ("min", "max", "median"))
    ax.fill_between(lv, lo, hi, color=s["color"], alpha=0.18, linewidth=0)
    ax.plot(lv, med, color=s["color"], marker=s["marker"], linestyle=s["linestyle"], label=short(v))
ax.set_xlabel("tile level (finer →)")
ax.set_ylabel("p95 of wanted → first exact (s)")
ax.set_title("The tail of the download delay, by level", loc="left", fontweight="bold")
ax.grid(alpha=0.3)
ax.legend(title="engine version", frameon=False)
show(fig, "01b_p95_by_level")

# %% [markdown]
# ## How to read the pictures
#
# - **First figure.** Compare the widths of one colour across panels at the same level: a wider segment is where that
#   version spends more time. Segments are medians, so a stage that is slow only sometimes shows in the diamond (the
#   p95 of the whole trip) and not in the bar. A wait's "started" is the first request of the pair, so a cancel and
#   its restart show as a longer wanted → started or started → loaded, not as two waits.
# - **Second figure.** A line above another with no band touching it is a real change at that level; touching bands are
#   noise at three repetitions.
# - **Limits.** Only waits that ended in an exact draw are counted here; the others are `never_drawn` in the summary record.
#   "Loaded" is `decoded_us`: the specification may keep decoding and
#   loading as one stage (§9).
