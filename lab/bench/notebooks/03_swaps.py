# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
# %% [markdown]
# # 03 — How big is a visible change, and what caused it?
#
# **Question.** When the picture visibly changes under a still or moving camera — a drape whose luma jumps, a mesh whose
# vertices move, a pixel that goes A → B → A — how large is the change, and what made it happen: a new drape or mesh
# arriving, a fallback being dropped, a cancelled load restarting? Is a version worse because it changes more often,
# or because each change is bigger?
#
# Reads `anomalies.parquet` of the valid runs. **Asked of the specification:** a nullable `cause` column on the rows of
# `flicker`, `texture_change` and `vertex_change` with `events` > 0, closed set `drape_arrived`, `mesh_arrived`,
# `fallback_dropped`, `cancel_restart`: what changed the draw set at the worst region of the frame (the checker can
# read it from the `/budget/draw` and `/budget/decisions` records around the frame). A row keeps its worst region:
# one point below is one frame's worst change, not every change of the frame.

# %%
import matplotlib.pyplot as plt
import numpy as np
from matplotlib.ticker import NullFormatter

from bench.analysis import anomaly_tables, swap_rates, swaps
from bench.repetitions import valid_runs
from bench.view import open_store, short, show, style

o = open_store()
by_version = {v: anomaly_tables(valid_runs(o.store, o.scenario, o.digest, v)) for v in o.versions}
sw = swaps(by_version)
rates = swap_rates(by_version)
print(o.scenario, o.digest, {short(v): len(t) for v, t in by_version.items()}, "valid runs; synthetic:", o.synthetic)
print(sw.groupby(["detector", "cause"]).size().to_string())

# %% [markdown]
# ## The size of a visible change against its cause
#
# Each small marker is the worst change of one frame; the large marker with the dark outline is the median for that
# version and cause. Versions sit side by side inside each cause, each with its own marker shape. The vertical axis is
# logarithmic. The dotted line is the checker's floor: below it a change is not flagged (the defaults of §5: two code
# values of luma, one aux pixel of four screen pixels).

# %%
panels = [("texture_change", "change of the drape's luma (code values, 8-bit)", 2.0),
          ("vertex_change", "displacement of the vertices (screen pixels)", 4.0)]
rng = np.random.default_rng(0)  # jitter only
fig, axes = plt.subplots(1, 2, figsize=(11.5, 4.9), layout="constrained")
nv = len(o.versions)
for ax, (det, label, floor) in zip(axes, panels):
    s = sw[sw["detector"] == det]
    causes = sorted(s["cause"].unique())
    for i, v in enumerate(o.versions):
        st = style(i)
        for j, c in enumerate(causes):
            m = s[(s["version"] == v) & (s["cause"] == c)]["magnitude"].to_numpy(np.float64)
            x = j + (i - (nv - 1) / 2) * 0.24
            ax.plot(x + rng.uniform(-0.07, 0.07, m.size), m, st["marker"], color=st["color"], alpha=0.3,
                    markersize=3.5, markeredgewidth=0)
            if m.size:
                ax.plot([x], [np.median(m)], st["marker"], color=st["color"], markersize=10, markeredgecolor="black",
                        markeredgewidth=1.4, label=short(v) if j == 0 else None)
    ax.axhline(floor, color="black", linestyle=":", linewidth=1)
    ax.set_yscale("log")
    ax.set_yticks([2, 3, 5, 10, 20, 30, 50], ["2", "3", "5", "10", "20", "30", "50"])
    ax.yaxis.set_minor_formatter(NullFormatter())
    ax.set_xticks(range(len(causes)), [c.replace("_", " ") for c in causes])
    ax.set_xlabel("cause of the change")
    ax.set_ylabel(label)
    ax.grid(axis="y", alpha=0.3, which="both")
    ax.set_title(det.replace("_", " "), loc="left", fontweight="bold")
axes[0].legend(title="engine version (median)", frameon=False, loc="upper left")
show(fig, "03a_size_by_cause")

# %% [markdown]
# ## How often, by cause
#
# Events per minute of flight, averaged over each version's valid runs; the hatch tells the version when colour is not
# enough. This is the other half of the question: a cause can be harmless in size and still frequent.

# %%
fig, axes = plt.subplots(1, 3, figsize=(13, 4.4), layout="constrained")
for ax, det in zip(axes, ("flicker", "texture_change", "vertex_change")):
    r = rates[rates["detector"] == det]
    causes = sorted(r["cause"].unique())
    width = 0.8 / nv
    for i, v in enumerate(o.versions):
        st = style(i)
        y = [float(r[(r["version"] == v) & (r["cause"] == c)]["per_minute"].sum()) for c in causes]
        ax.bar(np.arange(len(causes)) + (i - (nv - 1) / 2) * width, y, width * 0.92, color=st["color"], hatch=st["hatch"],
               edgecolor="white", linewidth=0.5, label=short(v))
    ax.set_xticks(range(len(causes)), [c.replace("_", "\n") for c in causes], fontsize=9)
    ax.set_ylabel("events per minute of flight")
    ax.set_title(det.replace("_", " "), loc="left", fontweight="bold")
    ax.grid(axis="y", alpha=0.3)
axes[0].legend(title="engine version", frameon=False)
show(fig, "03b_rate_by_cause")

# %% [markdown]
# ## How to read the pictures
#
# - **First figure.** If one cause sits higher than the others in every version, the fix is in what that cause does
#   (for example, how a dropped fallback is replaced), not in a version. If one version's median is above the others for
#   the same cause, that version makes the change bigger; compare it to the second figure for how often.
# - **Second figure.** A bar that is taller in one version for one cause is a change of rate. The flicker panel's
#   `cancel restart` bar is the cost of the loads that are cancelled and restarted.
# - **Limits.** A row keeps the worst region of a frame, so a frame with several changes counts its largest size once
#   (the rate sums events, the size does not). The cause is the checker's best reading of one region.
