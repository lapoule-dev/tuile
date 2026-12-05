# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The planted effects of the synthetic store are found where they were planted."""

from __future__ import annotations

import numpy as np

from bench.analysis import (
    AGL_EDGES_M,
    SPEED_EDGES_MPS,
    anomaly_tables,
    deficit_grid,
    frame_tables,
    lifecycles,
    swap_rates,
    waterfall,
)
from bench.repetitions import valid_runs
from bench.store import Store
from bench.synth import BASELINE, DIGEST, FINE_LEVEL, HOLEY, SCENARIO, SLOW_FINE


def test_the_waterfall_shows_the_queue_that_grows_at_fine_levels(store: Store) -> None:
    w = waterfall({v.version: lifecycles(valid_runs(store, SCENARIO, DIGEST, v.version)) for v in (BASELINE, SLOW_FINE)})
    q = w[w["milestone"] == "started"].set_index(["version", "tile_level"])["median_s"]
    fine, coarse = 17, 11
    assert q[(SLOW_FINE.version, fine)] > 2 * q[(BASELINE.version, fine)]
    assert q[(SLOW_FINE.version, coarse)] < 1.5 * q[(BASELINE.version, coarse)]
    assert FINE_LEVEL <= fine


def test_the_deficit_grid_puts_the_hole_episode_where_the_flight_is_fast_and_low(store: Store) -> None:
    grids = {v.version: deficit_grid(frame_tables(valid_runs(store, SCENARIO, DIGEST, v.version)))[0]
             for v in (BASELINE, HOLEY)}
    fast = len(SPEED_EDGES_MPS) - 2
    low = 0
    assert AGL_EDGES_M[low + 1] <= 100 and SPEED_EDGES_MPS[fast] >= 140
    assert grids[HOLEY.version][low, fast] > 4 * grids[BASELINE.version][low, fast]
    slow_high = grids[HOLEY.version][len(AGL_EDGES_M) - 2, 0]  # slow and high: untouched
    assert slow_high < 1.5 * grids[BASELINE.version][len(AGL_EDGES_M) - 2, 0]


def test_the_cancel_flicker_is_found_in_the_version_that_plants_it(store: Store) -> None:
    r = swap_rates({v.version: anomaly_tables(valid_runs(store, SCENARIO, DIGEST, v.version)) for v in (BASELINE, HOLEY)})
    f = r[(r["detector"] == "flicker") & (r["cause"] == "cancel_restart")].set_index("version")["per_minute"]
    assert f[HOLEY.version] > 3 * f[BASELINE.version]
    assert np.isfinite(f.to_numpy()).all()
