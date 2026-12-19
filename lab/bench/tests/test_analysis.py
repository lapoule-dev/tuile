# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""The planted effects of the synthetic store are found where they were planted."""

from __future__ import annotations

import numpy as np
import pandas as pd

from bench.analysis import (
    AGL_EDGES_M,
    SPEED_EDGES_MPS,
    anomaly_tables,
    change_class,
    deficit_grid,
    download_delay_figure,
    frame_tables,
    lifecycles,
    swap_rates,
    swaps,
    waits,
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
    f = r[(r["detector"] == "flicker") & r["after_cancel"]].groupby("version")["per_minute"].sum()
    assert f[HOLEY.version] > 3 * f[BASELINE.version]
    assert np.isfinite(f.to_numpy()).all()


def test_the_class_of_a_change_is_derived_from_the_levels() -> None:
    assert change_class(14, 15) == "finer"
    assert change_class(14, 17) == "finer"
    assert change_class(15, 14) == "coarser"
    assert change_class(15, 15) == "same level"


def test_a_change_is_bigger_the_more_levels_a_coarser_one_comes_back(store: Store) -> None:
    sw = swaps({BASELINE.version: anomaly_tables(valid_runs(store, SCENARIO, DIGEST, BASELINE.version))})
    tex = sw[sw["detector"] == "texture_change"]
    med = tex.groupby("gap")["magnitude"].median()
    assert med[-2] > med[-1] > 2 * med[1]  # a coarser level coming back is the large change
    cancel = tex.groupby("after_cancel")["magnitude"].median()
    assert cancel[True] > 1.2 * cancel[False]
    assert (tex["change"] == [change_class(a, b) for a, b in zip(tex["level_from"], tex["level_to"])]).all()


def lifecycle_rows(rows: list[tuple[str, float, float | None, float | None, bool]]) -> pd.DataFrame:
    """(resource, wanted_us, requested_us, first_exact_us, present_first) as a lifecycle frame (times in seconds)."""
    us = lambda v: np.nan if v is None else v * 1e6
    n = len(rows)
    return pd.DataFrame({
        "resource": [r[0] for r in rows], "wanted_us": [r[1] * 1e6 for r in rows],
        "requested_us": [us(r[2]) for r in rows], "first_exact_us": [us(r[3]) for r in rows],
        "present_first": [r[4] for r in rows], "tile_level": [14.0] * n, "decoded_us": np.nan, "drawable_us": np.nan,
        "uploaded_us": np.nan})


def test_a_cancel_and_its_restart_are_one_wait() -> None:
    lc = lifecycle_rows([
        ("mesh/a", 1.0, 1.1, None, True),   # attempt 1, cancelled
        ("mesh/a", 1.0, 1.9, 3.0, True),    # attempt 2, drawn exact two seconds after it was wanted
        ("mesh/b", 2.0, 2.1, None, True),   # never drawn
        ("mesh/c", 2.0, 2.1, 9.0, False),   # not wanted by the present view: not counted
    ])
    w = waits(lc)
    assert len(w) == 2
    a = w[w["resource"] == "mesh/a"].iloc[0]
    assert a["wait_s"] == 2.0 and a["started_us"] == 1.1e6
    fig = download_delay_figure(lc)
    assert fig["never_drawn"] == 1 and fig["max_s"] == 2.0 and fig["p95_s"] == 2.0
